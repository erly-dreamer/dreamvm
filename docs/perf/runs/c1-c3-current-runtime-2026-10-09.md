# C1/C3 current-runtime performance

The accepted authority cut does not close the C1/C3 performance objective.
The ordinary interpreter-only product has large CPU and application-time gaps
against pinned OTP. Ownership, compatibility and deletion validation are
necessary, but they do not establish removal of the structural performance
ceilings. Performance closure needs demonstrated improvements over the
pre-arc product as well as progress toward OTP.

## Measurement

The frozen file 02 authority-closeout source includes the fallible cold
match-spec owner correction. The ordinary default CLI uses jemalloc and no
generated execution. It is built with `cargo build --release -p dreamvm-cli`,
Rust 1.95.0, optimization level 3 and no PGO. The reference is OTP 29.0.5;
application compilation also uses pinned Elixir 1.20.3. No source, executable,
input, oracle or workload deadline changes during the campaign.

The AMD Ryzen AI MAX+ 395 host has no concurrent builds or unrelated workload
during measurement. Both sides use CPU 2 and one BEAM scheduler, warm page
cache and the powersave governor. OTP counter runs disable scheduler busy-wait.
Existing repository harnesses and committed BEAM fixtures supply the workloads.
Counter runs use three repetitions; Mix uses three alternating paired rounds.
No new benchmark or acceptance framework is introduced. Raw output, profiles,
source identities, hashes and replay records remain outside Git.

## Current CPU work

These are workload counters after the harness's same-VM boot subtraction.
Ratios are DREAM divided by OTP. Instructions measure work; cycles measure a
different aspect of execution and do not substitute for application time.

| Workload | DREAM instructions, billions | OTP instructions, billions | Instruction ratio | Cycle ratio |
| --- | ---: | ---: | ---: | ---: |
| Fib, argument 35 | 253.803 | 1.088 | 233.17 | 331.46 |
| Ring, 1,000 processes and 750,000 hops | 227.751 | 2.085 | 109.23 | 135.22 |
| Gen_server, 300,000 calls | 443.583 | 3.227 | 137.47 | 193.48 |
| Socket binary receive, existing bulk row | 2.487 | 3.814 | 0.65 | 0.53 |
| Socket list receive, existing bulk row | 591.569 | 7.515 | 78.72 | 76.64 |
| ETF round-trip, 500 iterations | 485.481 | 2.730 | 177.81 | 461.69 |

Completed rows pass their existing answer comparisons. The fib OTP instruction
boot share is 40%, so its exact net ratio remains startup-sensitive. The socket
binary DREAM boot share is 77%; that row is a diagnostic control, not a broad
throughput win. These qualifications do not erase the large message and term
work gaps. The daemon restart loses the outer core-counter runner's exit record;
its child completes the report with all selected rows and no failure marker.

The original binary-parse input, 1,048,576 bytes and 200 iterations, reaches
its existing 120-second correctness-run timeout without an answer. OTP returns
`{1048576,33816576,4096,4097,1044480}`. The harness labels missing output as a
correctness mismatch; this observation establishes a timeout, not a differing
computed answer. It continues through ETF and reports failure overall. The
limit remains unchanged, and there is no performance estimate for that row.

## Real application time

The existing Mix sampler provisions dependencies with the oracle, then measures
a fresh VM rebuilding the committed Plug+Bandit app and its fresh-VM no-op
control. Both use one scheduler and the same fixture tree.

| Workload | DREAM median seconds | OTP median seconds | Ratio |
| --- | ---: | ---: | ---: |
| Fresh-VM app rebuild | 68.801 | 0.359 | 191.65 |
| Fresh-VM no-op control | 6.335 | 0.227 | 27.91 |

DREAM rebuild samples range from 68.755 to 68.850 seconds; no-op samples range
from 6.303 to 6.347 seconds. Rebuilds produce the oracle's artifact names and
module set. Every no-op compiles no source and preserves its preceding
subject's artifact hashes. Cross-VM BEAM bytes differ; this harness checks the
artifact set and no-op preservation, not cross-VM byte identity or the compiled
application's runtime behavior. Existing behavioral evidence remains separate.
The boot proxy uses different subjects and is not subtracted from these rows.

## First profiles

User-cycle sampling uses the same release executable at 199 Hz. There are no
lost samples. These are coarse symbol self shares, not inclusive attribution,
exact invocation counts or predicted optimization gains.

On fib, dispatch has 20.09% of samples. Owner-word validation has 12.51%,
immediate classification 6.48%, module-literal classification 4.08% and operand
resolution 7.20%. Allocation entry and origin-index removal/admission are also
prominent, as are call-trace preflight and route snapshots. Source inspection
shows that ordinary local calls resolve an MFA and inspect trace routes before
entry. The profile therefore identifies repeated classification, allocation and
observability work alongside interpreter dispatch.

On the smaller ring profile, ArcSwap local-node access has 14.20%, microstate
phase transition 4.42%, PID projection 4.03% and live-generation lookup 3.50%.
Allocation-index admission/removal and allocation functions are prominent;
libc symbols also appear in the hot set. These shared symbols do not identify
one caller or prove that all their cost is removable. Microstate phase source
currently locks and samples time before checking its accounting enable flags.
The next investigation follows these concrete paths, preserving dynamic
statistics and trace behavior rather than deleting required accounting.

## Same-host pre-arc comparison

The follow-up reconstructs the committed full v0.8 baseline source from before
the architecture arc, with the latest erly source committed by that baseline's
commit time. An isolated target builds it unchanged with Rust 1.95.0 and the
release profile. Its original defaults include jemalloc, the old collector and
JIT. A second build changes only JIT activation, keeping the old collector and
other default features. The failed shared-cache attempt supplies no evidence.

The historical executables retain their original embedded OTP 29.0.1 and
Elixir 1.20.2. These are reconstructed source comparators, not the original
August executable or an isolated bisect of one C1/C3 change. Exact source,
feature and executable identities remain in the external record.

The existing interleaved runner measures the same current committed fixture
bytes and arguments on CPU 2, three rounds per row, with no builds in flight.
All variants return the same expected answer. These are full command wall times,
including startup and result formatting, with no boot subtraction. The ring and
gen_server inputs are smaller than the counter rows above and must not be
combined with their absolute measurements.

| Workload | Pre-arc default ms | Pre-arc interpreter ms | Current ms | Current / pre-arc default |
| --- | ---: | ---: | ---: | ---: |
| Ring, 1,000 processes and 100,000 hops | 164 | 160 | 3,123 | 19.04 |
| Gen_server, 10,000 calls | 200 | 198 | 1,796 | 8.98 |
| Fib, argument 35 | 97 | 2,829 | 16,677 | 171.93 |

Current fib is also 5.90 times slower than the reconstructed old interpreter.
The ring and gen_server controls change little when the old JIT is disabled.
The product regressions therefore cannot be attributed solely to the loss of
JIT execution. The comparison does not identify which individual change causes
the extra work, nor does it justify restoring the old ownership machinery.

The same current Mix harness and fixture also run against the reconstructed
pre-arc default. Its driver selects the same external OTP 29.0.5 and Elixir
1.20.3 roots used in the current campaign. Both campaigns pass the sampler's
artifact-set and no-op checks. They run serially on the same quiet host rather
than interleaving old and current builds; the adjacent OTP controls remain
close and do not show a comparable slowdown.

| Fresh-VM Mix workload | Pre-arc default seconds | Current seconds | Current / pre-arc default |
| --- | ---: | ---: | ---: |
| App rebuild | 4.539 | 68.801 | 15.16 |
| No-op control | 1.078 | 6.335 | 5.88 |

The preceding product already has OTP gaps. Making the current runtime faster
than that reference is the immediate regression-recovery boundary; it is not
OTP parity. The C1/C3 performance objective remains unfinished.

## Startup control

A quiet-host follow-up uses the existing interleaved runner and the same fib
fixture with argument zero. Frozen authority-closeout, hot-path, pre-arc and
pinned OTP executables all return zero. Three alternating rounds on CPU 2
have whole-command medians of 109, 109, 55 and 122 milliseconds respectively.
No build runs concurrently. This is a diagnostic control, not another
maintained performance row or a JIT performance result. The current startup
floor is below the pinned OTP full fib workload time, so startup alone does
not rule out meeting that row's recovery bar. Generated execution and its
complete command time still need measurement.

## Next work

1. Remove evidenced repeated work in ordinary calls, message delivery and
   term construction. Reuse admitted scopes and keep optional tracing and
   statistics cold when inactive, while preserving ownership, roots, dynamic
   enablement and exact OTP behavior. A profile identifies a starting point,
   not permission to remove checks or a causal speedup estimate.
2. Restore a C1/C3-compatible JIT path under the existing native-code design.
   Correct roots, reduction charging, yield/resume, RunLease and code lifetime
   must join a working local-call path. The old owning-term ABI cannot return.
3. Measure useful scheduler placement and scaling once per-process work is
   understood. Fixed residency and extra idle schedulers are not scale-out.

Retain the reconstructed default and interpreter as measurement references.
First recover and improve representative message, term and application time
relative to the pre-arc product. Continue toward the standing OTP parity bar;
regression recovery alone does not finish that objective. Measure each useful
implementation batch on the affected existing rows, using their correctness
checks and matched CPU/time evidence. Do not turn one profile into a private
optimization arc or demand a new full baseline after every small edit.

The existing performance bar already requires comparison with DREAM's previous
baseline, attribution of regressions and progress toward representative OTP
parity. Use existing rows and affected correctness checks to retain meaningful
improvements. A green preflight or a smaller metadata field alone cannot close
this objective. The current process-density qualification remains valid under
its stated bounds; CPU work takes priority over small per-process differences.

## Replay

Use the main checkout's on-disk Cargo target and scratch environment. Build and
measure serially, and record the executable identity before running:

```sh
cargo build --release -p dreamvm-cli
DREAM_CLI_BIN=/home/devuser/dream-main-disk/release/dreamvm \
  REPEAT=3 WORKLOADS='ring gen_server fib' FIB_N=35 \
  taskset -c 2 bash scripts/perf-counters.sh
DREAM_CLI_BIN=/home/devuser/dream-main-disk/release/dreamvm \
  REPEAT=3 SUBSYSTEM_ROWS='binary_parse etf_roundtrip socket_recv_binary socket_recv_list' \
  CPU_SET_S1=2 CPU_SET_S4=0-3 bash scripts/perf-subsystems.sh
DREAM_CLI_BIN=/home/devuser/dream-main-disk/release/dreamvm \
  ROUNDS=3 SCHEDULERS=1 taskset -c 2 bash scripts/perf-macro.sh
```

The historical command-time comparison uses `scripts/perf-ab-interleaved.sh`
with three labelled commands per row. Each command uses `taskset -c 2` and the
same fixture and arguments; the frozen binaries are the pre-arc default,
pre-arc interpreter and current default. The historical Mix comparison uses
`ROUNDS=3 SCHEDULERS=1 taskset -c 2 bash scripts/perf-macro.sh` with
`DREAM_CLI_BIN` pointing to the reconstructed default. Build and measurement
identities and the exact labelled replay commands remain outside Git.

## First runtime recovery cut

A matched quiet-host release comparison uses the same fixture bytes, inputs,
CPU 2, Rust 1.95.0 build class and interleaved runner as the historical
comparison. Three rounds include the frozen original C1/C3 executable, the
new cut, reconstructed pre-arc default and pinned OTP 29.0.5. The cut removes
inactive local-call preparation, duplicate lexical word decoding, disabled
accounting clock reads and repeated routed-delivery resolution. A closure-race
regression preserves missing destinations through exact ingress revalidation.

| Command time | Original C1/C3 median | New median | Pre-arc median | OTP median | Recovery ceiling |
| --- | ---: | ---: | ---: | ---: | ---: |
| Fib 35 | 16.736 s | 14.559 s | 0.098 s | 0.139 s | 0.139 s |
| Ring, processes 1000, hops 100000 | 3.119 s | 3.070 s | 0.162 s | 0.110 s | 0.162 s |
| Gen_server, requests 10000 | 1.770 s | 1.756 s | 0.204 s | 0.098 s | 0.204 s |

The ceiling is the larger qualified reference time. Fib improves 13.0% but
remains 104.74 times above its ceiling. Ring improves 1.6% and remains 18.95
times above its ceiling; that small improvement is preliminary. Gen_server's
0.8% change overlaps run variation and does not establish an improvement.
These are full command times, including startup, with no boot subtraction.
All four subjects return the same expected answer on each selected workload;
all three comparison commands finish successfully. No native execution is
restored in this cut. The recovery objective remains open.

The affected interpreter, trace/profile and NIF checks pass, as do focused
word-projection and route-publication laws. This checkpoint reuses unaffected
compatibility evidence and does not claim another full preflight. The frozen
new executable's SHA-256 is
`52568e5f14605eb431457f94cd104a53ecd4476194f6820e70d24740a8311c17`.
Exact labelled commands, build/test logs and all timing samples remain in the
same external evidence directory under the `hot-path` names.

## Selected native CLI admission diagnostic

The direct default-off `dreamvm-jit-cranelift/execution-word-jit` release
composition passes real generated execution, yield/resume, parent-capacity
deoptimization and completed-return sealing laws. These laws initially use
ordinary direct spawn. A quiet-host CLI comparison uses the unchanged fib 35
fixture, CPU 2 and the existing interleaved runner with frozen executables.

| Command time | Selected feature median | Pre-arc median | OTP median | Recovery ceiling |
| --- | ---: | ---: | ---: | ---: |
| Fib 35 | 16.011 s | 0.098 s | 0.138 s | 0.138 s |

All subjects return 9227465. Selected samples range from 15.999 to 16.067
seconds. This candidate establishes no performance recovery. The callable
batch publication already joins the original code server and dispatch owners;
the CLI's separate boot-driver admission fails to seed that callable lease
into its private candidate. Native nomination therefore declines this actual
entry path. Join the original current callable admission at that producer and
qualify boot-driver execution before remeasuring. Default execution stays off.

The measured executable SHA-256 is
`928a87b90171ba2ad2384652c730feb05e05d8fe72a4553660198d216d26969f`.
Build output, exact replay commands and raw samples remain outside Git under
the external evidence directory's `selected-jit` names.

## Original boot callable join

The boot-driver producer now retains the original current callable lease
before reserving and publishing its candidate. Exact original module identity
is checked; hidden and unpublished activated entries keep their existing
route. Actual boot-driver generated execution, yield/resume, capacity
fallback and integer-overflow fallback laws pass. The complete worker movement
law and direct-PID destination oracle also pass their affected checks.

The unchanged quiet-host comparison uses three interleaved rounds on CPU 2:

| Command time | Selected feature median | Pre-arc median | OTP median | Recovery ceiling |
| --- | ---: | ---: | ---: | ---: |
| Fib 35 | 1.254 s | 0.100 s | 0.139 s | 0.139 s |

Selected samples are 1.245, 1.254 and 1.325 seconds. Every subject returns
9227465. This is a 12.77-fold improvement over the failed native admission
candidate, but remains 9.02 times over the recovery ceiling. Default native
execution stays off; the recovery objective remains open.

A cycles-user profile of this executable records 273 samples with no lost
samples. SHA-256 block compression accounts for roughly 53% of self samples,
with additional compression and BIF ABI lookup/hashing costs. Generated text
is sampled, confirming actual native execution. The sample set identifies
repeated immutable fingerprint construction as the next owner; its percentages
are coarse attribution rather than a separate acceptance metric.

The executable SHA-256 is
`84af3c5ea47b874a8c148472ff8dbbcadccb95c3977e855b23739816bb481e72`.
Replay commands, timing logs and the raw profile remain outside Git under the
external evidence directory's `boot-selected` names.

## Existing native admission cut

Existing build rows join before canonical preparation. The original owner
checks, close mutex, waiter reservations and cold ABI qualification remain
unchanged. A simultaneous request-local namespace snapshot establishes no
benefit: source inspection confirms the existing semantic identity accessor
copies scalar facts rather than hashing, so the extra snapshot is removed. Focused actual execution, overflow, capacity
fallback, deduplication and reservation laws pass.

The same interleaved fib 35 comparison returns 9227465 for all subjects.
Selected command times are 1.240, 1.245 and 1.333 seconds; pre-arc median is
0.099 seconds and OTP median is 0.137 seconds. Compared with the preceding
1.254-second candidate, this does not establish a speedup. The recovery bar
remains unmet. A follow-up user-cycle profile still attributes roughly half
its samples to SHA-256, with substantial BIF lookup and ABI hashing cost.
Unsupported integer heads hash those inventories before lowering refuses
them; moving qualification after successful lowering is the next bounded cut.

The executable SHA-256 is
`c72045bad7dfa36c98b0918f891195ebae6cd0b7aa3904021ab561fe9e3241dc`.
Raw samples and profiles remain outside Git under `hash-cut` names. No native
default activation or full preflight acceptance is claimed.

## Eligible-product ABI qualification

Integer preparation now lowers and seals a source before qualifying the actual
helper and BIF ABI inventories. Rejected heads no longer pay that hashing cost;
eligible artifact keys still use actual producer facts. Store validation also
consumes its first exact fresh route instead of resolving it again. Affected
Store and artifact laws pass, including actual native yield/resume, overflow,
capacity fallback and suspended-native reload with ordinary soft purge.

Three matched interleaved rounds retain unchanged workloads and answers:

| Command time | Previous selected candidate | New candidate | Pre-arc | OTP | Recovery ceiling |
| --- | ---: | ---: | ---: | ---: | ---: |
| Fib 35 | 1.245 s | 0.300 s | 0.099 s | 0.138 s | 0.138 s |
| Ring, processes 1000, hops 100000 | 4.469 s | 3.162 s | 0.163 s | 0.111 s | 0.163 s |
| Gen_server, requests 10000 | 5.239 s | 1.948 s | 0.204 s | 0.097 s | 0.204 s |

Fib samples are 0.295, 0.300 and 0.366 seconds. Ring samples are 3.162,
3.162 and 3.163 seconds; gen_server samples are 1.936, 1.948 and 1.966
seconds. Fib improves 4.15-fold over the preceding selected candidate but
remains 2.17 times above its ceiling. The rejected-head change removes much
of the newly introduced native-tier message cost. Ring is near the accepted
interpreter baseline measured alongside it (3.194 seconds); gen_server still
regresses against its paired 1.770-second interpreter baseline. Neither message
row meets the recovery ceiling. The two changes are measured together, so no
independent route-validation speedup is claimed.

A follow-up user-cycle profile records 342 samples with none lost. Entry-thread
ABI hashing no longer dominates. Main-thread SHA-256, scheduler identity and
route work, hash-map insertion and generated text remain visible. These are
coarse attribution to guide the next cut, not individual acceptance metrics.

The executable SHA-256 is
`424d41bf8e305e8b350ef4297e0fb42e93e50afa8d2253e6a716780d2c15a945`.
Raw measurements and profiles remain outside Git under `rejection-cut` names.
The ordinary product default remains interpreter-only. Full recovery and
native default qualification remain open.

## Native readiness before scheduler handoff

The original weak executor observes its retained exact head artifact before
native nomination. Unsupported and pending calls keep their original bytecode
state without native control or scheduler reentry. Cold requests still submit
canonical work without waiting; generation binding remains downstream under
the original lease. Actual execution, fallback, purge and reservation laws
pass. The fused tail fixture rejects a non-head entry and wrong arity.

| Command time | Selected candidate | Pre-arc | OTP | Recovery ceiling |
| --- | ---: | ---: | ---: | ---: |
| Fib 35 | 0.284 s | 0.100 s | 0.139 s | 0.139 s |
| Ring, processes 1000, hops 100000 | 3.141 s | 0.163 s | 0.111 s | 0.163 s |
| Gen_server, requests 10000 | 1.861 s | 0.206 s | 0.098 s | 0.206 s |
| Fib 0 startup control | 0.176 s | 0.052 s | 0.120 s | 0.120 s |

All subjects return the same answer. Fib 35 samples are 0.281, 0.284 and
0.372 seconds. Ring samples are 3.109, 3.141 and 3.145 seconds; gen_server
samples are 1.853, 1.861 and 1.862 seconds. The preceding selected comparison
is not interleaved in this run, so small changes are preliminary. Paired
interpreter medians remain 3.171 seconds on ring and 1.767 seconds on
gen_server. The startup control shows cold-tier overhead on trivial work,
independent of the remaining native-body cost. The historical runtime uses
compile-on-eighth-call admission; restoring that passive generation-qualified
policy is the next bounded startup correction.

A profile of a fresh ordinary CLI fib 35 invocation samples generated text.
This qualifies cold submission through the new probe in addition to the
prewarmed execution laws. It does not accept every native execution contract
or a default switch. The executable SHA-256 is
`ada2eb6b1321b72eff55edc9cead47ab1ed828802c6b04e506146605960209cd`.
Raw commands, samples and profiles remain outside Git under `readiness-cut`
names. No measured row meets its recovery ceiling.

## Historical cold-call threshold on original generations

The selected service restores the historical eighth-call compiler trigger.
Bounded weak rows observe original callable generations without adding an
activation or purge pin. Ready sealed entries bypass this policy; unsupported
arities stay in bytecode. Actual retained metadata is budgeted and released
at close. The default lifecycle build adds no observation directory.
Focused observation, reservation, native execution, reload, purge and actual
trace-interruption checks pass. The ordinary product default stays unchanged.

| Command time | Selected candidate | Pre-arc | OTP | Recovery ceiling |
| --- | ---: | ---: | ---: | ---: |
| Fib 35 | 0.255 s | 0.101 s | 0.138 s | 0.138 s |
| Ring, processes 1000, hops 100000 | 3.147 s | 0.160 s | 0.111 s | 0.160 s |
| Gen_server, requests 10000 | 1.858 s | 0.207 s | 0.098 s | 0.207 s |
| Fib 0 startup control | 0.141 s | 0.055 s | 0.121 s | 0.121 s |

Three interleaved rounds return matching answers. Fib samples are 0.242,
0.255 and 0.256 seconds; startup samples are 0.140, 0.141 and 0.146 seconds.
Ring samples are 3.099, 3.147 and 3.185 seconds; gen_server samples are
1.828, 1.858 and 1.866 seconds. Compared with the preceding non-interleaved
candidate, startup improves and the message changes remain within variation.
Paired interpreter medians are 3.235 seconds on ring and 1.775 seconds on
gen_server. The selected gen_server regression remains. No measured row
meets its ceiling, so neither performance recovery nor default activation is
accepted.

The executable SHA-256 is
`24884c09b386c3129129334cb84192dd307c0e8b3c645f7559b43871ab9da379`.
Raw commands and samples remain outside Git under `hotness-cut` names.

## Ordinary detach and current external-call admission

New send sessions advance in their original running root scope without an
initial zero-work retry. The bounded detach path retains its discovered graph
when no hybrid maps require replacement, matching the existing synchronous
path and avoiding a second graph walk and unused scratch allocation.
Focused detach, fault, collection and shared-hybrid laws pass.

Current external and generic apply targets retain original CodeServer callable
admission. Reconstructing an Activated owner prevents their selected native
nomination. The real generic apply caller now reaches native yield; an actual
major collection precedes resume and preserves its ordinary heap-backed
ancestor arguments for the second apply. Native/apply laws and selected send,
external-call and live-frame purge oracles pass. These changes are measured
together; no independent detach or scheduling gain is claimed.

| Command time | Previous selected candidate | Integrated candidate | Pre-arc | OTP | Recovery ceiling |
| --- | ---: | ---: | ---: | ---: | ---: |
| Ring, processes 1000, hops 100000 | 3.119 s | 2.638 s | 0.160 s | 0.111 s | 0.160 s |
| Gen_server, requests 10000 | 1.857 s | 3.998 s | 0.204 s | 0.098 s | 0.204 s |

Three interleaved rounds return matching answers. Ring candidate samples are
2.625, 2.638 and 2.638 seconds; preceding selected samples are 3.092, 3.119
and 3.124 seconds. Gen_server candidate samples are 3.988, 3.998 and 4.007
seconds; preceding selected samples are 1.843, 1.857 and 1.863 seconds.
Ring improves about 15%, but gen_server regresses 2.15-fold. Neither meets
its recovery ceiling, and the regression prevents candidate acceptance.

Fib 35 samples are 0.279, 0.283 and 0.294 seconds versus pre-arc and OTP
medians of 0.096 and 0.138 seconds. The preceding selected candidate is not
interleaved for this row. Startup candidate samples of 0.140, 0.187 and
0.195 seconds have a large minimum-to-median spread; the OTP samples also
vary (0.086, 0.097 and 0.120 seconds). They do not qualify a new startup
comparison. Full recovery and default activation remain open.

A fresh gen_server user-cycle profile records 831 samples with none lost.
Allocation-origin admission/removal, allocation/deallocation, hash-map
insertion and hashing account for much of the sampled cost. Compiler SCC
preparation and native request submission are visible. Newly admitted
external calls expose repeated canonical preparation after the saturated
cold-call threshold. Restoring the historical compile-once treatment of
unsupported heads is the next bounded investigation, while transient resource
refusals must remain retryable. This profile guides the cut and makes no
independent allocation or helper performance claim.

The executable SHA-256 is
`6aa7da9b893ca827e589377c985bea26e0a59301c6a7991c4181065e2a696ec2`.
Raw commands, samples and profile remain outside Git under `send-detach-cut`
names.

## Definite unsupported preparation on original generations

The existing weak cold-call row retains definite unsupported status for its
original callable generation. Ready owned artifacts still take precedence.
Pending work remains pending, and transient allocation, lowering, sealing or
worker refusals remain retryable. A delayed transient observation cannot erase
the definite unsupported result. Canonical preparation now distinguishes a
structurally unsupported body from typed resource and preparation failures.
Focused cold-call, reservation and real native execution laws pass.

| Command time | Previous warmup candidate | Integrated candidate | Pre-arc | OTP | Recovery ceiling |
| --- | ---: | ---: | ---: | ---: | ---: |
| Ring, processes 1000, hops 100000 | 3.104 s | 2.581 s | 0.161 s | 0.111 s | 0.161 s |
| Gen_server, requests 10000 | 1.863 s | 1.710 s | 0.200 s | 0.097 s | 0.200 s |
| Fib 35 | Not paired | 0.256 s | 0.097 s | 0.139 s | 0.139 s |
| Fib 0 startup control | Not paired | 0.144 s | 0.052 s | 0.120 s | 0.120 s |

The existing harness interleaves three rounds on CPU 2 with pinned OTP
29.0.5 using `+S 1:1 +sbwt none`. All answers match. Ring candidate samples
are 2.569, 2.581 and 2.604 seconds; preceding warmup samples are 3.076,
3.104 and 3.126 seconds. Gen_server candidate samples are 1.708, 1.710 and
1.715 seconds; preceding warmup samples are 1.844, 1.863 and 1.876 seconds.
These matched comparisons include the integrated send, detach, callable and
unsupported-preparation cuts, with gains of about 17% and 8%. The preceding
bad gen_server candidate is not interleaved in this run; its earlier 3.998
seconds remains evidence of the repaired regression, not an independent
measurement of this cut's gain.

Fib samples are 0.244, 0.256 and 0.268 seconds; startup samples are 0.141,
0.144 and 0.144 seconds. Remaining ceiling ratios are 1.84 for fib, 1.20
for startup, 16.03 for ring and 8.55 for gen_server. No row meets its ceiling.

A fresh user-cycle profile uses the same real fib fixture with argument 40
to reduce startup's share. It records 849 samples with none lost. ArcSwap
LocalNode access accounts for 12.98%, PID local-part qualification 3.51%,
and LiveSet generation 2.66%. Native loan publication and parent access
account for 2.82% and 2.23%; generated code is also visible. This leaf profile
identifies runtime custody and identity qualification as the next source
investigation. It does not attribute all those samples to a specific caller,
qualify a new maintained benchmark, or justify removing lifecycle checks.

The executable SHA-256 is
`b3274356e8882257c9a1af5fbd8c7b19c90c10a0bdce29b2cef4b22805d63b5d`.
Raw commands, samples and profile remain outside Git under `terminal-policy`
names. Ordinary product defaults remain interpreter-only; performance recovery
and native default qualification remain open.

## Single qualification within native borrowers

Active BEAM projection performs its original fresh lease validation once,
then keeps execution-kind ordering and exhaustive root-field checks within
that borrower. Native integer reads recognize only the canonical NonValue
sentinel, with every other word retaining its original term projection once.
Existing lease laws and real native yield, overflow, purge, tracing and major
collection laws pass. No proof survives a callback or scheduler turn.

| Command time | Previous selected candidate | Integrated candidate | Pre-arc | OTP | Recovery ceiling |
| --- | ---: | ---: | ---: | ---: | ---: |
| Ring, processes 1000, hops 100000 | 2.573 s | 2.534 s | 0.162 s | 0.112 s | 0.162 s |
| Gen_server, requests 10000 | 1.696 s | 1.692 s | 0.204 s | 0.098 s | 0.204 s |
| Fib 35 | Not paired | 0.246 s | 0.097 s | 0.138 s | 0.138 s |
| Fib 0 startup control | Not paired | 0.119 s | 0.051 s | 0.088 s | 0.088 s |

The same existing interleaved harness returns matching answers. Ring candidate
samples are 2.512, 2.534 and 2.564 seconds, versus 2.567, 2.573 and 2.594
seconds for the preceding selected candidate. This is a small matched gain;
gen_server samples overlap at 1.688, 1.692 and 1.702 seconds versus 1.688,
1.696 and 1.734 seconds. Fib samples are 0.233, 0.246 and 0.330 seconds;
the large upper spread and absence of a paired preceding candidate limit gain
attribution. Startup samples are 0.118, 0.119 and 0.121 seconds, with a fresh
OTP reference of 0.087, 0.088 and 0.089 seconds. Its lower OTP median also
changes this run's recovery ceiling; do not reuse an unrelated earlier boot
control. No row meets its ceiling.

The executable SHA-256 is
`d40d57ff6c6aef7ee0c91ad5104bb3b99ac063aecaa69a778d316d6fa9f51e93`.
Raw commands and samples remain outside Git under `single-qualification`
names. Performance recovery and default native activation remain unaccepted.

## Unused hybrid inverse table and fresh Mix comparison

Ordinary detach avoids the unused node-to-hybrid dependency table while
retaining complete graph discovery and the existing hybrid path. Focused
hybrid, fault, deep-graph and writable-pin laws pass. Three matched rounds
show no speedup: ring medians are 2.574 seconds versus 2.533 seconds for the
preceding selected candidate; gen_server medians are 1.697 versus 1.692
seconds. Ring samples are 2.566, 2.574 and 2.575 seconds versus 2.515,
2.533 and 2.710 seconds. Gen_server samples are 1.681, 1.697 and 1.714
seconds versus 1.671, 1.692 and 1.732 seconds. This deletion of unused
planning work carries no measured CPU gain claim.

The frozen selected executable also runs the existing fresh-VM Mix sampler,
with three alternating paired rounds, scheduler count one and CPU 2. Oracle
provisioning builds dependencies before measurement. Each rebuild compiles
the committed Plug+Bandit app; the following no-op retains that exact tree.

| Fresh-VM Mix command | Selected candidate | Qualified pre-arc | Pinned OTP | Recovery ceiling |
| --- | ---: | ---: | ---: | ---: |
| App rebuild | 99.516 s | 4.539 s | 0.361 s | 4.539 s |
| No-op control | 7.513 s | 1.078 s | 0.228 s | 1.078 s |

Rebuild candidate samples are 99.439, 99.582 and 99.516 seconds; OTP samples
are 0.366, 0.357 and 0.361 seconds. No-op samples are 7.512, 7.535 and
7.513 seconds versus 0.228, 0.228 and 0.227 seconds. Each rebuild produces
the exact reference artifact set, and each no-op compiles no source and leaves
its immediately preceding manifest unchanged. This boundary does not assert
cross-engine byte identity or application execution equivalence. The pre-arc
reference reuses the earlier qualified same-host sampler; it is not paired in
this new run. The earlier accepted interpreter snapshot's rebuild and no-op
medians are 68.801 and 6.335 seconds, also not interleaved here. The new
selected composition clearly does not demonstrate recovery or default
performance acceptance.

A separate one-round diagnostic wraps the same sampler's DREAM commands in
user-cycle sampling at 199 Hz. Its profiled wall times do not replace the
unprofiled measurements. The rebuild profile has about 19,000 samples with
none lost: passive callable-generation matching accounts for 25.85%, weak
lifetime observation for 4.71%, and heap execution-word relocation for 16.44%.
The no-op profile shows the same classes at 9.27%, 1.79% and 14.45%.
Source review finds temporary weak-reference creation on every passive match
and a full expired-row sweep before every known cold hit. Those repeated
observations are the next bounded correction. Heap replacement remains a
separate substantial cost; the leaf profile does not identify every caller.

The executable SHA-256 is
`d13fb94521bdeccbddc7bcfb0151425459d5e2f5945bd948a1e5061b67051e03`.
Raw measurements and profiles remain outside Git under `no-hybrid-inverse`
and `current-selected-macro` names. JIT default acceptance remains pending.


## Same-source native qualification after passive observation cleanup

The current source removes temporary weak-reference creation from exact
callable matching, compares cheap row fields first, and prunes expired cold
observations only on admission misses. Direct message append also avoids
constructing an unused replacement layout. Both compositions below contain
these changes; the only build difference is the owning backend's direct
`execution-word-jit` feature. Three rounds use the existing interleaved
harness, real fixtures, CPU 2 and the pinned OTP single-scheduler command.

| Command time | Selected native | Same-source interpreter | Pre-arc | OTP | Recovery ceiling |
| --- | ---: | ---: | ---: | ---: | ---: |
| Fib 35 | 0.245 s | 15.059 s | 0.098 s | 0.138 s | 0.138 s |
| Ring, processes 1000, hops 100000 | 2.507 s | 2.483 s | 0.161 s | 0.111 s | 0.161 s |
| Gen_server, requests 10000 | 1.634 s | 1.621 s | 0.202 s | 0.098 s | 0.202 s |

Every command returns the same answer. Fib selected samples are 0.233,
0.245 and 0.332 seconds; interpreter samples are 14.974, 15.059 and
15.117 seconds. The selected median is 98.37 percent lower, qualifying
ADR 0053's required same-source improvement on this maintained realistic
workload. It still exceeds the recovery ceiling by 1.78 times. This result
does not accept the overall performance goal or the default candidate.

Ring selected samples are 2.491, 2.507 and 2.536 seconds versus interpreter
2.447, 2.483 and 2.729 seconds. Gen_server samples are 1.633, 1.634 and
1.701 seconds versus interpreter 1.554, 1.621 and 1.626 seconds. These
small differences do not establish a meaningful selected speedup. The
remaining ceiling ratios are 15.57 for ring and 8.09 for gen_server.
Mix overhead and integrated correctness acceptance remain pending.

The selected executable SHA-256 is
`851bc0831ec7cbd6d55878496ba276c40016d6a343a0e2bf805a590374207b08`.
The same-source interpreter executable SHA-256 is
`c3debe59055fb39af865b240ea7c9794335b19449c7e6da8d677e634023c6e8e`.
Raw commands and samples remain outside Git under `cold-observation` names.


### Fresh Mix after passive observation cleanup

The same frozen selected executable completes three rounds of the existing
Mix sampler, scheduler count one and CPU 2. Rebuild samples are 70.658,
70.449 and 70.571 seconds, giving a 70.571-second median versus the prior
selected 99.516-second median. No-op samples are 6.707, 6.662 and 6.720
seconds, giving a 6.707-second median versus 7.513 seconds. This integrated
cut reduces rebuild time by 29.09 percent and no-op time by 10.73 percent.
The comparison uses separate runs on the same quiet host; it does not isolate
passive lookup from the included direct-append planning deletion.

Fresh pinned OTP medians are 0.357 seconds for rebuild and 0.227 seconds
for no-op. Existing qualified pre-arc ceilings remain 4.539 and 1.078
seconds. Remaining ratios are 15.55 and 6.22. Each rebuild produces the
exact reference artifact set; each no-op compiles zero sources and preserves
its immediately preceding manifest. These checks do not assert cross-engine
BEAM byte identity or application execution equivalence. The same-current-
source interpreter Mix control remains pending, so the older interpreter
snapshot alone cannot isolate remaining JIT overhead. Raw output remains
outside Git as `cold-observation-selected-macro.log`.


### Same-source interpreter Mix control

The frozen same-source interpreter completes the same three-round Mix
sampler on CPU 2 with one scheduler. Rebuild samples are 66.040, 65.987
and 66.113 seconds; no-op samples are 6.159, 6.176 and 6.169 seconds.
Its medians are 66.040 and 6.169 seconds, versus selected 70.571 and
6.707 seconds. Selected overhead remains 6.86 percent for rebuild and
8.72 percent for no-op. These are separate qualified runs from the same
source and host, not an alternating selected/interpreter pair. Each run
alternates with pinned OTP and satisfies the original artifact-set and
no-op manifest checks. Interpreter OTP medians are 0.360 and 0.228
seconds. Both DREAM compositions still miss the pre-arc recovery ceilings.

The weak matching correction removes the large added cost, but this
comparison does not justify opening the selected default. The next
integrated cut removes linear known-hit cold-directory searches and
measures checked amortized import growth. Heap-growth behavior was absent
from both frozen executables in this comparison. Raw output remains
outside Git as `cold-observation-interpreter-macro.log`.


## Indexed observations and amortized import measurement

The integrated selected cut uses binary cold-key lookup in the same fixed
box, checked amortized Fragment capacity, and the ordinary fitting
NativeRecord tail writer. Focused policy, native execution, field alias,
capacity and rollback laws pass. The existing three-round Mix sampler
on CPU 2 records rebuild samples of 72.149, 72.079 and 71.993 seconds,
and no-op samples of 6.680, 6.696 and 6.665 seconds. Medians are 72.079
and 6.680 seconds. Both original artifact-set and no-op manifest checks
pass. Fresh OTP medians are 0.371 and 0.228 seconds.

This does not demonstrate another CPU improvement over the prior selected
70.571 and 6.707 seconds. These are separate runs, and the rebuild OTP
control also shifts from 0.357 to 0.371 seconds; do not attribute the small
change to one source edit. Existing recovery ceilings remain 4.539 and
1.078 seconds. The source-level removal of repeated searches and exact-size
growth does not substitute for observed recovery. Native default acceptance
and every maintained metric's performance acceptance remain open.

The executable SHA-256 is
`db3aec77962aa842af92f0daad1edf3055a49bc10140e78b7c7ce1e601b6153a`.
Raw output remains outside Git as `amortized-import-indexed-cold-macro.log`.
The next binary-matching source-view cut and test-only migration cleanup
are absent from this frozen executable.

## Cursor source reuse

The selected cursor cut retains the original qualified immutable binary
view when publishing a distinct advanced match context. Moving and fitting
alias laws preserve the original cursor, exact lease and source view;
the affected real-BEAM matching and wide-bitfield oracle tests pass.

The unchanged maintained binary-parse row still exits without an answer
at its 120-second correctness limit. This establishes no measured speedup
and no differing computed result.

The executable SHA-256 is
`a81b0f6e90aeacd4ff2da49f1f932fe374748dfbb824a3ab30e000da6e913524`.
Raw output remains outside Git as `context-source-reuse-binary-parse.log`.

A bounded 35-second user-cycle profile of that same original input on CPU 2
records 6,973 samples with no loss. Allocation has 8.18 percent self share,
origin admission 8.44 percent, origin removal 7.44 percent and allocator
deallocation 5.04 percent. These coarse symbol shares support removing
per-match temporary allocations; they neither isolate their callers nor
predict a speedup. The actual opcode clones its command vector and prepares
multiple temporary result and operand buffers for every field match.
The next cut borrows command metadata from the original retained instruction
owner. Raw profile data remains outside Git as
`context-source-reuse-binparse-profile.data`.

## Borrowed commands and inline parser scratch

The combined selected cut removes per-opcode command cloning and the
temporary combined operand vector. Small extracted-value and result-ordinal
lists use existing inline scratch storage, with fallible spill for wider
groups. The fitting HAMT binary-accounting cut is also present. Affected
real-BEAM mismatch and pinned-OTP bitfield tests pass.

The unchanged maintained binary-parse row still produces no answer before
its 120-second correctness deadline. These source cuts therefore establish
no measured parser recovery. The timeout remains open; further temporary
allocation reductions alone are not qualified as sufficient. Native default
qualification and the message and application performance gaps remain open.

The executable SHA-256 is
`0993b4b6d594b5b3a969871bfd334ee08f4c828a6d1f4ceac7d1271251f7e485`.
Raw output remains outside Git as `borrowed-inline-match-binary-parse.log`.
Subsequent test-only refusal diagnostic changes are absent from this binary.

## Integrated matching and identity follow-up

The next frozen ordinary default includes fitting binary-match execution,
PID and reference Fragment imports, original class projection and lazy bounded
import validation. It also includes the process-trace routing and synchronous
spawn-limit corrections and sibling physical drive during embedded boot.
The subsequent startup failure sealing correction is absent. Rust, build
class, pinned toolchains, CPU 2 and powersave governor remain unchanged.
No build or test runs concurrently with these measurements.

The existing interleaved runner uses three rounds and the original command
inputs. All variants return the same expected answer.

| Command | Current median ms | Pre-arc default median ms | OTP median ms | Recovery ratio |
| --- | ---: | ---: | ---: | ---: |
| Ring, 1,000 processes and 100,000 hops | 2,564 | 163 | 112 | 15.73 |
| Gen_server, 10,000 calls | 1,566 | 207 | 97 | 7.57 |
| Fib, argument 35 | 247 | 99 | 140 | 1.76 |

Current samples are 2,559, 2,564 and 2,713 ms for ring; 1,546, 1,566 and
1,568 ms for gen_server; and 238, 247 and 254 ms for fib. The ratio uses
the slower adjacent reference. These results establish no material recovery
from the preceding message measurements; every row still misses its ceiling.
They do not attribute the small gen_server change to one source edit.

The unchanged binary-parse row again produces no answer before its
120-second correctness deadline. No parser counters are reported for that
failed row, and no differing computed result is established. Fitting matching
and identity cuts alone therefore do not close the execution-time gaps.

The executable SHA-256 is
`fc30676174257f7ea2f69e9c6354514e14d80807097fc33bf65202f9c1980b37`.
Raw source and input identities and command output remain outside Git as
`integrated-correctness-source-identity.txt`,
`ring-integrated-correctness.log`, `gen_server-integrated-correctness.log`,
`fib-integrated-correctness.log` and
`integrated-correctness-binary-parse.log`.

Fresh user-cycle profiles use the same executable and existing larger core
inputs: ring with 750,000 hops and gen_server with 300,000 calls. They return
750 and 300,000 respectively. Sampling at 199 Hz records 3,614 and 8,115
samples with no loss. ArcSwap local-node access has 10.94 and 9.91 percent
self share; PID projection has 4.15 and 3.23 percent. Origin admission and
removal total 6.82 and 4.48 percent. Root admission remains visible in both.
These are coarse leaf shares, not predicted recoverable costs. Requested
DWARF caller stacks are empty in runtime samples, so these profiles do not
identify which ArcSwap caller owns the dominant share. An inline hash
directory experiment is not justified from these leaves alone.

Raw data and reports remain outside Git as
`integrated-correctness-ring-profile.data` and
`integrated-correctness-gen-server-profile.data`, with adjacent `.txt` and
`.log` files. These diagnostic profiles do not provide new command-time
qualification or a claim about scaling.

## Message caller attribution

A separate diagnostic release adds only `-C force-frame-pointers=yes` to
the ordinary release recipe. Its source also includes startup failure sealing
and the corrected quota-retry law. This executable is not a command-time
comparator. The same larger ring and gen_server inputs return their expected
750 and 300,000 answers, with 3,469 and 8,033 samples and no loss.

Frame-pointer stacks resolve the runtime callers that the preceding DWARF
capture cannot unwind. Ring inbox staging and publication have 32.65 percent
inclusive share. Owned-term import preparation admits the complete destination
root inventory before discovering that a nonmoving tail install fits. Actual
import also prepares copying plans. The next complete import cut qualifies the
original detached sources and destination capacity before requesting that
inventory, retaining the original batch for the unchanged fallback on a miss.

Ring also probes four send-side consumers separately, each reacquiring the
same resident to discover that an ordinary send needs none of them. These
negative probes account for 3.69 percent of total samples in ArcSwap access
alone. One classification from the original pending holder can nominate the
relevant consumers while leaving their current source qualification in place.

Gen_server inbox and signal publication have 13.62 percent inclusive share;
send settlement has 9.82 percent. These shares identify implementation
boundaries, not additive savings or proof that either cut closes the large
command-time gap. The ordinary release still needs fresh measurements after
integration and affected correctness checks.

The diagnostic executable SHA-256 is
`a859dd196c3a6ded3b11b7dc9ccbdfcb55e643119d14e31e935a0b1c377f7207`.
Source and flags remain outside Git in
`current-frame-pointer-diagnostic-identity.txt`. Raw data and caller reports
are `current-frame-pointer-ring-profile.data`,
`current-frame-pointer-gen-server-profile.data` and the adjacent
`current-frame-pointer-*-callers.txt` files.


## Fitting inbox imports and send-side nomination

An ordinary release combines fitting Owned inbox imports before root inventory
with one ephemeral send-side consumer nomination. Fitting imports retain the
canonical copy plan, semantic allocation charge and existing record writers.
Moving imports still admit the complete root inventory. Downstream scheduler
publication now retains an admission guard only when that inventory actually
runs, including the native-only consumer. Identity records use the existing
qualified PID and reference writers rather than forcing a second planning pass.

The corrected affected nextest batch passes its real trace, Port, alias,
publication and import laws. The initial batch exposes the old scheduler's
mandatory-inventory assumption; the fix preserves both publication paths.
Workspace acceptance is still pending.

The frozen ordinary executable has SHA-256
`0d8f43a236be8b9c9e4a7272f48c0e62ebc7865e180faf734993e383aecd3a79`.
It uses release defaults without frame pointers or PGO. CPU 2 is quiet with the
powersave governor. The existing interleaved harness runs three rounds against
the adjacent preceding frozen ordinary executable, pre-arc default and pinned
OTP 29.0.5. Every answer matches the unchanged input's expected result.

| Command | Current median ms | Preceding median ms | Pre-arc median ms | OTP median ms | Recovery ratio |
| --- | ---: | ---: | ---: | ---: | ---: |
| Ring | 2,149 | 2,557 | 166 | 111 | 12.95 |
| Gen_server | 1,477 | 1,531 | 207 | 98 | 7.14 |
| Fib 35 | 249 | 251 | 99 | 139 | 1.79 |

Current ring samples are 2,099, 2,149 and 2,237 ms; preceding samples are
2,540, 2,557 and 2,558 ms. Current gen_server samples are 1,464, 1,477 and
1,480 ms; preceding samples are 1,529, 1,531 and 1,555 ms. Fib samples are
249, 249 and 251 ms against 251, 251 and 253 ms. Recovery ratios use the
slower fresh reference, so small reference variation changes the ceiling.

The combined cut improves ring by 15.96 percent and gen_server by 3.53 percent.
Fib shows no meaningful gain. This campaign does not attribute improvement to
one edit within the combined cut. None of these rows meets the recovery bar.
Mix rows retain their preceding campaign; parser completion is not remeasured
because this cut does not change its known failing execution boundary.

External raw evidence stays under the existing `c1-post-closeout-perf` scratch
root: `inbox-send-cut-source-identity.txt`, `ring-inbox-send-cut.log`,
`gen_server-inbox-send-cut.log`, `fib-inbox-send-cut.log` and
`integrated-inbox-send-side-corrected-focused.log`. The identity record joins
source, build flags, inputs, harness, executables and toolchains.


## Bounded parser caller attribution

A 35-second diagnostic samples the unchanged maintained parser input through
its existing frame-pointer executable. Its source precedes the inbox cut, which
does not alter the parser boundary. This is caller attribution, not a fresh
ordinary-default timing or a completed correctness answer. The bounded stop
captures 6,970 samples without loss; it does not rerun the full timeout.

Binary-match settlement consumes 34.18 percent of sampled CPU time. Within it,
`try_term_tail_build` consumes 15.62 percent and `ResidentBinaryMatchAnswer`
planning consumes 13.24 percent. The stateless BIF installation branch consumes
13.00 percent, mostly integer `band` dispatch at 7.69 percent. That dispatch
includes heap-number conversion and result construction. These are inclusive
shares of total samples, not additive independent speedup predictions.

Source review establishes that rematching through the stateless terminal occurs
only after `NeedsInventory`. The profile does not establish that duplication as
a principal cost. The next bounded candidates therefore examine ordinary match
construction and qualified immediate bitwise arithmetic, preserving canonical
publication, signed arbitrary-precision fallback and complete moving roots.

Raw evidence remains external: `current-frame-pointer-binparse-profile.data`,
`current-frame-pointer-binparse-profile.log` and
`current-frame-pointer-binparse-callers.txt` under the existing scratch root.
The executable identity is the preceding frame-pointer diagnostic identity.

The ordinary affected library and supported native-only scheduler clippy checks
now pass after ownership-specific lint cleanup. This closes those diagnosed
stages; it does not claim a green workspace acceptance sweep.


## Maintained mutual recursion and tail-chain timing

The same frozen ordinary inbox-cut executable measures two maintained inputs
that source and committed-BEAM inspection identify as admissible native bodies:
`rec_mutual:mf(32)` and `jit_tailchain:run(100000000)`. The latter's ordinary
wrapper reaches the local ping/pong tail cycle. Earlier zero-slot-frame mutual
functions are not the maintained `mf/mg` body. This is a source qualification,
not a new per-invocation instrumentation claim.

The existing interleaved harness runs three quiet CPU-2 rounds against pre-arc
DREAM and pinned OTP. Answers agree at 2,178,309 and 100,000,000 respectively.

| Command | Current median ms | Pre-arc median ms | OTP median ms | Recovery ratio |
| --- | ---: | ---: | ---: | ---: |
| Mutual recursion | 200 | 72 | 110 | 1.82 |
| Tail chain | 310 | 151 | 192 | 1.61 |

Mutual current samples are 161, 200 and 203 ms, pre-arc samples 64, 72 and
75 ms, and OTP samples 102, 110 and 138 ms. Tail current samples are 294,
310 and 314 ms, pre-arc samples 150, 151 and 153 ms, and OTP samples 190,
192 and 193 ms. Neither row meets its slower-reference recovery ceiling.
The mutual row has visible command-time variation, but every current sample
exceeds every reference sample. Existing source identity and executable hashes
remain those of the preceding ordinary inbox-cut timing campaign.

External raw records are `mutual-native-covered.log`,
`tailchain-native-covered.log`, their per-variant stderr files, exit records
and the exact replay `native-covered-measure.py`. No new native leaf handoff
is inferred to help: current cross-module certificates cannot preserve a
callee Return poll and both source bindings by folding it into a caller poll.
That larger complete boundary remains required for fused external execution.


### Recursion counters isolate execution work

The unchanged maintained counter harness supplies three repeated CPU-2 samples
with per-binary boot subtraction. It uses mutual input 40 and tail-chain input
100,000,000, distinct from the smaller command-time mutual input. Both current
and pre-arc binaries produce matching answers against the same pinned OTP.

| Row | Current instructions | Pre-arc instructions | OTP instructions | Current cycles | Pre-arc cycles | OTP cycles |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Mutual recursion | 30.330 B | 15.694 B | 12.010 B | 7.995 B | 2.874 B | 2.620 B |
| Tail chain | 3.803 B | 2.110 B | 2.942 B | 0.971 B | 0.511 B | 0.527 B |

The adjacent pre-arc campaign's OTP cycles are 2.615 B and 0.525 B, consistent
with the current campaign. Instruction boot shares are current 2/11 percent,
pre-arc 1/4 percent and OTP 6/20 percent for mutual/tail respectively. Mutual
execution remains 1.93 times its pre-arc instruction ceiling and 2.78 times its
cycle ceiling. Tail execution remains 1.29 and 1.84 times its OTP ceilings;
the pre-arc win requires OTP parity. Command startup therefore does not explain
these execution gaps.

Source review finds no reduction overcharging: original calls and returns each
pay once, and certified resume skips the paid debit. No required poll or
checked arithmetic can be removed on that observation alone. The next native
candidate must identify extra hot emission or demonstrated bridge cost rather
than treating command-time differences as generated-body attribution.

External reports are `native-covered-current-counters.log` and
`native-covered-prearc-counters.log`; `native-covered-counter-identity.txt`
records executable, input and harness hashes and the exact row settings.
The small-band differential checks and small-field extraction/real-BEAM
bitfield checks pass. Their performance effects are not measured yet.


## Nonmoving export and arithmetic candidate

The next ordinary release combines direct nonmoving send-source export,
guaranteed-small binary extraction, small `band` operands, existing immediate
BIF result terminals and operation-local native constant bounds. Required
moving inventory, source refresh, allocation charges, original statepoint
debits, interrupt polls and overflow deopt remain. No cross-module native fusion
or guard-based range analysis is introduced.

The frozen executable SHA-256 is
`610ea6c613d21fb39a59de97bf37588764c0a1545fdfc48b73f4be2363af5bf5`.
The unchanged interleaved harness runs three quiet CPU-2 rounds with release
defaults, no frame pointers or PGO. All computed answers match their controls.

| Command | Current median ms | Preceding median ms | Pre-arc median ms | OTP median ms | Recovery ratio |
| --- | ---: | ---: | ---: | ---: | ---: |
| Ring | 2,078 | 2,100 | 166 | 111 | 12.52 |
| Gen_server | 1,465 | 1,446 | 207 | 97 | 7.08 |
| Fib 35 | 250 | 253 | 101 | 138 | 1.81 |
| Mutual recursion | 159 | not sampled | 65 | 100 | 1.59 |
| Tail chain | 286 | not sampled | 152 | 190 | 1.51 |

Current/preceding samples are ring 2,067/2,078/2,272 versus
2,100/2,100/2,103 ms; gen_server 1,453/1,465/1,485 versus
1,437/1,446/1,464 ms; fib 234/250/254 versus 250/253/255 ms.
These do not establish a meaningful additional message or fib gain.
Current mutual samples are 157/159/165 ms and tail samples 286/286/287 ms.
Their command-time controls lack an adjacent preceding variant, so instruction
counters carry the native-cut comparison rather than earlier wall medians.

### Native arithmetic counters

The existing boot-subtracted counter rows use mutual input 40, tail input
100,000,000 and three repetitions on CPU 2.

| Row | Current instructions | Preceding instructions | OTP instructions | Current cycles | Preceding cycles | OTP cycles |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Mutual recursion | 29.000 B | 30.330 B | 12.010 B | 7.895 B | 7.995 B | 2.626 B |
| Tail chain | 3.003 B | 3.803 B | 2.942 B | 0.858 B | 0.971 B | 0.520 B |

Tail instructions decrease by 21.04 percent and observed cycles by about
11.64 percent. Mutual instructions decrease by 4.39 percent; its cycle shift is
small. Native fuel already stays in SSA and publishes only at exits, so a
hypothesized per-step budget memory dependency is rejected by source.
Mandatory epoch loads remain. Tail instructions are close to OTP, but cycles
remain 1.65 times OTP.

An owned-child debugger capture of this same ordinary executable follows the
actual selected entry's local call into the generated tail body. Its steady
ping/pong loop spans body offsets `0x381` through `0x5db`. Successful arithmetic
guards jump over interleaved deopt publication and epilogues, spreading the hot
loop across those cold blocks. Fuel remains in a register, and the required
epoch load is present. Marking the original exit blocks cold is a bounded
layout candidate; this inspection establishes no performance gain or reason
to remove a guard. The external capture is `current-tail-native-entry-gdb.log`.

### Completed parser pass

A diagnostic completes the same parser bytecode with 1 MiB and one pass,
rather than repeating the maintained full input's known timeout. Every control
returns `{1048576,33816576,4096,4097,1044480}`. Current samples are
1,747/1,752/1,911 ms, preceding samples 1,897/1,900/1,907 ms, pre-arc
213/215/217 ms and OTP 87/89/90 ms. The current median is 7.79 percent lower
than the preceding build. This measures the combined arithmetic cut, not one
edit, and remains 8.15 times the slower reference. The maintained 200-pass row
is unqualified after this change; the smaller diagnostic does not accept it.

Focused source-detach GC/refusal/trace and native yield/deopt/overflow checks
pass, as do immediate-result brand/latch/fallback laws. The immediate-result
checkpoint initially fails compilation on a private constructor and test borrow;
the correction uses exported canonical bounds and distinct lexical call scopes.
JIT lint cleanup is separate from the frozen executable; integrated acceptance
remains pending.

External raw records include `message-native-arithmetic-source-identity.txt`,
`*-message-native-arithmetic.log`, `message-native-arithmetic-counters.log`,
`parser-one-pass-message-native-arithmetic.log` and their exact replay files.
Affected correctness records are `send-detach-native-bounds-focused.log` and
`immediate-return-corrected-focused.log`. No row here meets its recovery bar.

### Integrated correctness diagnosis

The integrated gate reports only the workspace clippy stage red, with test
lint failures in `dreamvm-process`. The prepared correction moves unchanged
migration tests after production items and preserves explicit refusal matching.
Other gate stages pass. Its affected clippy recheck remains pending.

The complete workspace nextest run reports 8,880 passes and two failures.
The active-once TCP fixture returns its expected payload but takes about
17 seconds against its original timing bound. The same unchanged test also
takes about 17 seconds alone, so workspace contention does not explain it.
Its stopwatch includes setup and close; the result does not locate a wakeup
delay. The TLS close/receive differential passes its first seven fresh-VM
shapes, then reaches the unchanged 90-second bound on `recv_after_close`
without output. Current SSL uses OTP BEAM controllers. The old native
read-half lock explanation in that test's comments is obsolete. Boot,
handshake, close and subsequent controller-call completion need separate
diagnosis before assigning a cause or accepting either boundary.

The parser source-loan and native cold-exit layout checkpoints follow this
frozen sweep. Their affected checks and performance measurements are pending;
the preceding integrated result does not validate those new edits. External
records are `message-native-arithmetic-gate.log`,
`message-native-arithmetic-workspace-nextest.log` and
`tcp-active-idle-quiet-rerun.log`.

The unchanged TLS differential subsequently passes all shapes alone in
100.53 seconds. This does not explain or repair its loaded-run failure.
A temporary TCP fixture stage capture locates 16.341 seconds inside
`gen_tcp:listen`, before active receive. Its diagnostic markers then exhaust
the original outer cap before the remaining stages complete. The capture is
attribution rather than acceptance evidence, but establishes that the
whole-run upper assertion cannot attribute the observed setup cost to socket
wakeup. The original fixture still returns the expected payload alone.
Measure the actual active receive window while retaining its original bounds;
keep cold socket setup CPU cost visible as a separate performance owner.
External records are `ssl-close-recv-quiet-rerun.log` and
`tcp-active-stage-diagnostic.log`. Temporary fixture substitution is restored.

A subsequent bounded last-shape probe on the original sweep's debug CLI and
pinned OTP completes with `recv_after_close -> {error,closed}` on both. DREAM's
markers place SSL application startup at 335 ms, pair creation at 483 ms,
close completion at 13 ms and direct receive completion at 3 ms. Its first
main marker appears about 10.9 seconds into the VM clock. This quiet probe
does not reproduce the loaded failure or assign its cause to controller
monitor delivery. The selected closing/dead-route and monitor-await source
review finds no concrete lost-DOWN path. Keep stage capture available if the
failure recurs during required acceptance, rather than widening deadlines or
repeatedly launching the full workspace. External records are
`ssl-stage-probe-source-identity.txt`, `ssl-stage-dream-debug.log` and
`ssl-stage-otp.log`.

The corrected real TCP fixture starts the peer's unchanged 800 ms delay after
active-once is armed and returns monotonic milliseconds around only the
active receive. DREAM reports 803 ms against pinned OTP's 801 ms; whole DREAM
execution remains 17.146 seconds. The original 700 to 3,500 ms wake band,
4-second receive and independent 20-second whole-test cap are unchanged.
This closes the timing assertion's setup attribution defect, not the cold
socket setup performance gap. The existing parser cursor law also passes
after reserving the additional descriptor consumed by its added fitting step;
the other affected cursor, bitfield, refusal, fault and native exit checks pass.
External records are `tcp-active-receive-window-dream.log`,
`tcp-active-receive-window-otp.log`, `parser-cold-layout-focused-corrected.log`
and `parser-source-join-reserve-corrected.log`.

## Fitting parser source and cold native exits

The next ordinary release retains the exact binary-match source through fitting
tail preparation and marks original native publication exits cold. It adds no
runtime selector, range facts, changed polls or debit policy. Its executable
SHA-256 is
`e63e7cecbff01b9bfa4e6af8118a322567c84eef916773359e1204ebdf5ae555`.
Focused parser and native exit checks, affected all-target clippy and formatting
pass. The integrated
workspace sweep above predates these checkpoints; final acceptance remains open.

Three quiet CPU-2 rounds use the unchanged interleaved harness and matched
answers. The adjacent preceding executable is the nonmoving export and
arithmetic candidate, rather than the older inbox candidate.

| Command | Current median ms | Preceding median ms | Pre-arc median ms | OTP median ms |
| --- | ---: | ---: | ---: | ---: |
| Fib 35 | 244 | 250 | 98 | 137 |
| Mutual recursion | 156 | 160 | 65 | 100 |
| Tail chain | 280 | 283 | 151 | 189 |
| Parser, one pass | 1,678 | 1,766 | 227 | 88 |

Current/preceding samples are fib 227/244/325 versus 247/250/301 ms,
mutual 155/156/157 versus 157/160/161 ms, tail 279/280/284 versus
268/283/286 ms, and parser 1,668/1,678/1,841 versus 1,751/1,766/1,807 ms.
Fib and tail overlap substantially; their medians alone do not establish a
speedup. The completed parser diagnostic improves by 4.98 percent but remains
7.39 times the slower reference. Its smaller input still does not qualify the
maintained 200-pass parser row.

The existing boot-subtracted counter harness uses mutual input 40, tail input
100,000,000 and three repetitions on the same quiet CPU.

| Row | Current instructions | Preceding instructions | Current cycles | Preceding cycles | Current OTP cycles |
| --- | ---: | ---: | ---: | ---: | ---: |
| Mutual recursion | 28.995 B | 29.013 B | 7.329 B | 7.905 B | 2.634 B |
| Tail chain | 3.054 B | 2.994 B | 0.820 B | 0.849 B | 0.521 B |

The preceding campaign's OTP cycles are 2.642 B and 0.525 B. Mutual cycles
improve by 7.29 percent with negligible instruction change; its smaller
command-time row improves by 2.50 percent. Tail cycles improve by 3.42 percent
while instructions rise by 2.00 percent. Keep this tradeoff visible rather than
claiming universal native improvement. Mutual remains about 2.55 times its
pre-arc cycle ceiling, and tail about 1.57 times OTP. No measured recovery row
qualifies. Ordinary cons construction is the next source-proven repeated
preparation owner; its actual share and any candidate gain need measurement.

External records are `parser-source-native-cold-source-identity.txt`,
`parser-one-pass-source-native-cold.log`, `*-source-native-cold-wall.log`,
`parser-native-cold-current-counters.log`,
`parser-native-cold-previous-counters.log` and their replay files.

## Lexical fitting cons construction

The next ordinary release qualifies an opcode's cons inputs through one lexical
source loan and publishes through the existing canonical writer. It removes
temporary portable plans, pins and scratch vectors from a fitting `PutList`.
Capacity misses retain the complete-root fallback, original request and charges.
The executable SHA-256 is
`009d003e286287e78117becb4465fffe54d89bb965d528cd351e576ef48930cf`.
All affected focused checks and all-target term, GC and interpreter clippy pass.
Independent source review finds no ownership or refusal blocker.

Three quiet CPU-2 rounds retain the unchanged interleaved harness and matched
answers. The adjacent preceding executable is the fitting parser and cold-exit
candidate, not the earlier arithmetic candidate.

| Command | Current median ms | Preceding median ms | Pre-arc median ms | OTP median ms |
| --- | ---: | ---: | ---: | ---: |
| Ring | 2,088 | 2,091 | 159 | 111 |
| Gen_server | 1,457 | 1,458 | 205 | 98 |
| Fib 35 | 232 | 240 | 99 | 138 |
| Parser, one pass | 1,613 | 1,681 | 216 | 89 |

Current/preceding samples are ring 2,084/2,088/2,385 versus
2,050/2,091/2,138 ms, gen_server 1,435/1,457/1,459 versus
1,451/1,458/1,472 ms, fib 226/232/243 versus 233/240/246 ms, and parser
1,602/1,613/1,744 versus 1,678/1,681/1,695 ms. Ring, gen_server and fib
samples overlap their adjacent controls; no meaningful gain is established
for those rows. The one-pass parser median decreases by 4.05 percent, with
some sample overlap, and remains 7.47 times its slower reference. It does not
qualify the maintained full parser row. No recovery row qualifies.

The modest parser benefit does not establish that ordinary construction explains
the larger compiler and message gaps. Subsequent cuts need attribution to those
actual workloads rather than assuming that every removed allocation matters.
Integrated acceptance remains pending; the earlier loaded TLS differential
failure is still unexplained despite passing quiet probes.

External records are `single-cons-fitting-source-identity.txt`,
`single-cons-fitting-focused.log`, `single-cons-fitting-clippy.log`,
`{ring,gen_server,fib}-single-cons-fitting.log`,
`parser-one-pass-single-cons-fitting.log` and their replay files.

A fresh user-cycle profile of ring with its existing 1,000-process,
750,000-message input records 7,365 samples with none lost. Coarse symbol
self shares include ArcSwap local-node debt access at 9.34 percent, allocation
origin admission and removal at 3.81 and 3.74 percent, and microstate home
transition at 2.30 percent. Host-operation sender capture and sender drop have
0.78 and 0.67 percent. These shares identify repeated ownership-context and
allocation work for source review; they are not inclusive caller attribution or
proof that those contracts can be removed. Raw profile records are
`single-cons-ring-profile.{data,log,txt}`.

## Exact native small-interval membership

Actual mutual native assembly keeps scalar banks, fuel and parent count in
registers; it does not reveal repeated recursive stack spills. Required canonical
parent loads, return coordinates and epoch polls remain. The two-bound arithmetic
guard materializes two comparisons and combines their Boolean results. Exact
wrapping interval translation replaces that guard with one unsigned comparison
without omitting either bound or adding inferred facts. Original independently
proved single-bound guards remain unchanged.

The ordinary release executable SHA-256 is
`5bbf20e209dde7bad3b5f79d19ab5679d4f634a6733863c53975c71022646e3c`.
Affected native checks and all-target backend clippy pass, including real-BEAM
overflow deopt, yield/resume, parent-capacity deopt and object emission.

Three quiet CPU-2 interleaved rounds match answers against the adjacent lexical
cons executable, pre-arc DREAM and pinned OTP.

| Command | Current median ms | Preceding median ms | Pre-arc median ms | OTP median ms |
| --- | ---: | ---: | ---: | ---: |
| Fib 35 | 243 | 243 | 101 | 140 |
| Mutual recursion | 154 | 160 | 65 | 100 |
| Tail chain | 275 | 281 | 157 | 190 |

Current/preceding samples are fib 238/243/320 versus 231/243/290 ms, mutual
142/154/156 versus 143/160/161 ms, and tail 272/275/276 versus
280/281/282 ms. Fib and mutual samples overlap; tail's median decreases by
2.14 percent. These command observations do not attribute gain to instruction
count alone.

The unchanged boot-subtracted counter harness uses mutual input 40 and tail
input 100,000,000 with three repetitions.

| Row | Current instructions | Preceding instructions | Current cycles | Preceding cycles | Current OTP cycles |
| --- | ---: | ---: | ---: | ---: | ---: |
| Mutual recursion | 28.710 B | 29.038 B | 7.353 B | 7.360 B | 2.611 B |
| Tail chain | 3.078 B | 3.078 B | 0.836 B | 0.839 B | 0.518 B |

Mutual instructions decrease by 1.13 percent with little cycle change. Tail
instructions remain unchanged; its cycle change is also small. The preceding
OTP cycle observations are 2.639 B and 0.516 B. Neither native row meets its
recovery ceiling. Do not widen the modest arithmetic result into a claim of
structural recovery.

External records are `unsigned-interval-source-identity.txt`,
`unsigned-interval-focused.log`, `unsigned-interval-clippy.log`,
`*-unsigned-interval-wall.log`, `unsigned-interval-{current,previous}-counters.log`,
their replay files, and `single-cons-mutual-native-body.log`.

## Lexical fitting tuple construction

The next ordinary release constructs fitting `PutTuple` values through one
source loan and one final header/field buffer. The original prepared-plan
consumer shares the canonical single-tuple preflight and writer. Existing
writer paths retain their explicit starts; only the validated tuple stage
derives its Boxed/Interior geometry. The preceding cons shortcut also regains
the original literal resolver's atom identity, generation and reserved checks.
The executable SHA-256 is
`62c36365ce000444789981cb8f4f694bb4b21d719f29dbe8e70b9e2d40a2d68b`.
Focused tuple, cons, original writer fault, heap/stack, deep accumulator and
pinned-OTP list-edge checks pass, as does affected all-target clippy.

Three quiet CPU-2 interleaved rounds retain matched answers and compare the
adjacent exact-interval executable with both references.

| Command | Current median ms | Preceding median ms | Pre-arc median ms | OTP median ms |
| --- | ---: | ---: | ---: | ---: |
| Ring | 2,041 | 2,091 | 158 | 112 |
| Gen_server | 1,416 | 1,446 | 205 | 98 |
| Fib 35 | 241 | 243 | 99 | 138 |
| Parser, one pass | 1,614 | 1,610 | 216 | 88 |

Current/preceding samples are ring 2,029/2,041/2,167 versus
2,063/2,091/2,095 ms, gen_server 1,391/1,416/1,427 versus
1,441/1,446/1,451 ms, fib 228/241/243 versus 238/243/243 ms, and parser
1,606/1,614/1,619 versus 1,608/1,610/1,612 ms. Ring and gen_server medians
decrease by 2.39 and 2.07 percent. Ring's samples overlap; parser and fib
establish no meaningful gain. These modest observations do not close the
message or compiler gaps, and no recovery row qualifies.

External records are `tuple-fitting-source-identity.txt`,
`tuple-fitting-focused.log`, `tuple-fitting-clippy.log`,
`{ring,gen_server,fib}-tuple-fitting.log`, `parser-one-pass-tuple-fitting.log`,
`cons-literal-identity-focused-corrected.log` and their replay files.


## Combined structural recovery candidate

The normal default release combines generated acyclic external callers,
inline stateless result construction, checked-small arithmetic and same-owner
receiver-tail copying. Its executable SHA-256 is
`cc40a4fba4822312856e41d71b0ae1a14315a196c8b4702598f58df6e9e31af1`.
It uses the ordinary release profile, no PGO or RUSTFLAGS, pinned OTP 29.0.5,
and the existing interleaved sampler on CPU 2. The preceding control is the
frozen lexical tuple executable. Raw artifacts remain outside Git.

| Command | Current median ms | Preceding median ms | Pre-arc median ms | OTP median ms |
| --- | ---: | ---: | ---: | ---: |
| Ring | 2,074 | 2,052 | 163 | 111 |
| Gen_server | 2,245 | 1,409 | 206 | 98 |
| Fib 35 | 282 | 242 | 98 | 139 |
| Parser, one pass | 31,432 | 1,612 | 217 | 89 |

Current/preceding samples are ring 2,060/2,074/2,268 versus
2,022/2,052/2,109 ms, gen_server 2,237/2,245/2,260 versus
1,396/1,409/1,426 ms, fib 267/282/283 versus 241/242/245 ms, and parser
31,408/31,432/31,579 versus 1,609/1,612/1,620 ms. All compared outputs match.
Ring establishes no improvement. Gen_server regresses by 59.33 percent;
the one-pass parser diagnostic regresses by a factor of 19.50. Fib samples
are also slower. This combined candidate is unaccepted. The one-pass
diagnostic does not qualify the maintained full parser workload.

Fresh flat sampling of this normal executable identifies allocator and origin
index functions as 83.59 percent of parser self samples. Semantic function
analysis and instruction analysis also appear. DWARF unwinding yields little
caller attribution, so these samples do not assign allocation costs to a
specific admission path or establish that the heap representation requires
them. Gen_server likewise retains substantial allocation and origin-index
work. These profiles are diagnostic, separate from normal command timings.

Source review identifies a concrete late-admission cost: acyclic forwarding
calls can perform service preparation, binding, continuation and scratch
allocation before actual binary or compound arguments fail the Small-only
native frame requirement. The correction checks actual argument classes under
the original lexical lender before service work, preserving supported native
coverage. Sealed external-call presence is also derived once rather than
rescanned on each native run. Their effects still require measurement.

External records are `structural-recovery-source-identity.txt`,
`structural-recovery-default-release-build.log`,
`{ring,gen_server,fib}-structural-recovery.log`,
`parser-one-pass-structural-recovery.log`, their replay files,
`structural-recovery-{parser,gen-server}-profile-callers.txt`,
`same-owner-direct-copy-root-laws-exact.log`,
`same-owner-direct-copy-real-beam.log`, and
`checked-small-arithmetic-focused.log`.

## Early actual native argument admission

The next ordinary release checks the actual Small-only argument contract
before native service preparation and derives sealed external-call presence
once at attachment. It retains the generated caller product and original
ABI, source, root and dispatch owners. Its executable SHA-256 is
`6170439feab02efef4e2da35bd4bb543d195aa86b3ba06571de6defb4aa5db6d`.
The existing CPU-2 interleaved sampler, ordinary release profile, pinned
OTP 29.0.5 and lexical tuple control are unchanged. All answers match.

| Command | Current median ms | Lexical tuple median ms | Pre-arc median ms | OTP median ms |
| --- | ---: | ---: | ---: | ---: |
| Ring | 2,089 | 2,038 | 160 | 110 |
| Gen_server | 1,402 | 1,423 | 205 | 96 |
| Fib 35 | 239 | 242 | 96 | 137 |
| Parser, one pass | 1,453 | 1,614 | 215 | 89 |

Current/control samples are ring 2,063/2,089/2,221 versus
2,030/2,038/2,042 ms, gen_server 1,389/1,402/1,421 versus
1,407/1,423/1,424 ms, fib 237/239/240 versus 230/242/244 ms, and parser
1,443/1,453/1,564 versus 1,612/1,614/1,624 ms. The correction removes the
combined candidate's 31,432-ms parser and 2,245-ms gen_server regressions.
Parser additionally improves by 9.98 percent against the lexical tuple
control. Messaging and fib do not establish a further win against that
control. No maintained recovery row meets its ceiling, and this one-pass
diagnostic does not qualify the full parser workload.

This separates one implementation error from the broader representation
question. Unsupported actual native inputs repeatedly paid preparation work
before frame rejection. The earlier allocator-heavy profile describes that
regressed build; it cannot identify what dominates the corrected executable.
Receiver graph copying remains a selected design cost. Its direct-copy
implementation can also repeat source discovery on a late capacity miss,
but current evidence does not establish the frequency or CPU share of those
misses. Those questions require attribution on the corrected source before
a further ownership or copying design decision.

External records are `native-entry-preflight-source-identity.txt`,
`native-entry-preflight-default-release-build.log`,
`{ring,gen_server,fib}-native-entry-preflight.log`,
`parser-one-pass-native-entry-preflight.log` and their replay files.

Corrected-build diagnostic profiles collect 799 parser and 786 gen_server
cycle samples with the existing DWARF stack method. Parser no longer has
the regressed build's dominant allocator/origin signature: Index removal
and admission contribute 4.70 and 2.41 percent of self samples. Gen_server's
largest individual symbol is ArcSwap `LocalNode::with` at 8.96
percent; dispatch, identity projection, term lending, root admission and
allocation remain distributed. Caller unwinding is still limited, and
these short samples cannot assign an inclusive cost or prove a redesign
choice. They support tracing repeated original publication/lending
boundaries before further graph-copy specialization.

Source review also finds a retry path for saturated native preparation
refusals, but its wrappers mix stable source refusal, resource failure
and compiler invariants. No actual hot rejected source has been identified
on the corrected parser. Blanket refusal caching is therefore unsupported.

The associated external files are
`native-entry-preflight-{parser,gen-server}-profile.data`,
`native-entry-preflight-{parser,gen-server}-profile.log` and
`native-entry-preflight-{parser,gen-server}-profile-callers.txt`.

A bounded gen_server diagnostic increases the captured DWARF stack from
8,192 to 65,528 bytes on the same frozen executable. It still fails to
recover useful runtime callers. The run returns the expected 10,000 and
records 375 samples with two lost chunks while the integrated test sweep
is active. It supplies no timing comparison or inclusive attribution.
Increasing stack capture again is not a justified next step; remaining
boundary attribution needs a working unwind method. The raw record is
`native-entry-preflight-gen-server-wide-stack.data` and its report and log
remain outside Git.


## Lexical identity descriptor sources

The normal default release reuses the owner lender's immutable B5 source for
PID and reference descriptor projection. Exact descriptor validation remains;
standalone views retain their original full-source refusal order. Its SHA-256
is `996d34dccb58a8f78f0455ce774cd502036ed3a37dfb01752a67aadc0dba6a60`.
Existing affected identity, relocation, resource and publication laws pass.
The updated cold native-admission law also passes using the real unsupported
dynamic fun head in a partially supported fixture module. Offline assembled
Phoenix lock validation passes after adding the scheduler's triomphe edge.

The existing CPU-2 interleaved commands compare this ordinary release against
the frozen early-argument-admission release and both qualified references.
The host has no Cargo, rustc or nextest process during measurement. No PGO or
RUSTFLAGS applies. All answers match.

| Command | Current median ms | Preceding median ms | Pre-arc median ms | OTP median ms |
| --- | ---: | ---: | ---: | ---: |
| Ring | 2,039 | 2,066 | 161 | 111 |
| Gen_server | 1,379 | 1,419 | 204 | 97 |
| Fib 35 | 243 | 242 | 96 | 138 |
| Parser, one pass | 1,442 | 1,442 | 217 | 90 |

Current/preceding samples are ring 2,006/2,039/2,254 versus
2,056/2,066/2,127 ms, gen_server 1,372/1,379/1,386 versus
1,383/1,419/1,442 ms, fib 236/243/245 versus 238/242/245 ms, and parser
1,438/1,442/1,454 versus 1,437/1,442/1,442 ms. Ring and gen_server medians
fall by 1.31 and 2.82 percent, but their samples overlap. Parser and fib
establish no gain. No recovery row qualifies; the one-pass diagnostic still
does not accept the maintained full parser workload.

The preceding integrated workspace nextest completes without fail-fast:
8,879 pass, seven fail and seven time out, with 107 skipped. The native
cold-admission failure is the stale unsupported-multiply premise corrected
above. The remaining failures cover binary/unicode and calendar escripts,
protocol consolidation, IEx completion, flat-body memory, ETS, filename,
address parsing, Mnesia, xmerl and TLS socket-close receive. Empty child
output and deadlines do not prove one shared runtime cause or justify
loosening limits. Diagnose affected paths before another integrated sweep.

A quiet exact replay of `binary_module_matches_otp` still reaches its original
60-second DREAM limit with no child output. The identical battery extracted
without edits also reaches that limit on the frozen ordinary corrected-gate
release, with no output and approximately one CPU active. The failure is not
confined to the broad sweep or debug executable class. This does not yet
distinguish source parsing, evaluation, execution or output publication; the
next diagnosis must locate the active runtime work before changing code.
`binary-module-quiet-replay.log` and
`binary-module-normal-release-replay.log` retain these results outside Git.

Raw records are `identity-projection-source-identity.txt`,
`identity-projection-default-release-build.log`,
`identity-projection-focused.log`, `cold-unsupported-head-corrected.log`,
`phoenix-locks-corrected-check.log`, `{ring,gen_server,fib}-identity-projection.log`,
`parser-one-pass-identity-projection.log`, and
`structural-corrected-workspace-nextest.log`. They remain outside Git.

## Tokenless direct-send eligibility

The normal release corrects the direct-send producer's confusion between a
sequential trace destination and an active current token. Ordinary local PID
sends always describe a trace destination. Tokenless sends can now enter the
existing same-owner direct-copy consumer; current tokens retain canonical
propagation and events. Tokenless direct arrival retains receiver token Reset.
The pinned-OTP reset differential, committed scheduler trace oracle and affected
real-BEAM send, receive, mailbox-cap and collection-root checks pass.

The ordinary release SHA-256 is
`19fb9b5da9231c55ec29869ee3c6cfc977cb25f34f285badea84c95a0dc4c859`.
The existing CPU-2 commands interleave it with the frozen identity-source
release, qualified pre-arc release and OTP. No Cargo, rustc or nextest process
runs during measurement; the host observation is 99 percent idle. No PGO or
RUSTFLAGS applies. All answers match.

| Command | Current median ms | Preceding median ms | Pre-arc median ms | OTP median ms |
| --- | ---: | ---: | ---: | ---: |
| Ring | 2,155 | 2,053 | 157 | 112 |
| Gen_server | 1,417 | 1,359 | 202 | 99 |
| Fib 35 | 242 | 245 | 100 | 138 |
| Parser, one pass | 1,442 | 1,445 | 217 | 88 |

Current/preceding samples are ring 2,051/2,155/2,166 versus
2,005/2,053/2,073 ms, gen_server 1,391/1,417/1,423 versus
1,358/1,359/1,402 ms, fib 239/242/243 versus 241/245/252 ms, and parser
1,440/1,442/1,447 versus 1,437/1,445/1,463 ms. Ring and gen_server medians
increase by 4.97 and 4.27 percent. Fib and parser samples overlap. This cut
establishes no performance win or qualified recovery row. Eligibility alone
does not establish how often the direct consumer completes; its fitting and
same-owner admission can still decline. Further attribution must distinguish
successful direct-copy work from misses and fallback before selecting a design
change. The one-pass diagnostic does not accept the full parser workload.

Raw records are `direct-send-token-gate-source-identity.txt`,
`direct-send-token-gate-default-release-build.log`,
`direct-send-token-gate-host.log`, `direct-send-token-gate-reset-oracle.log`,
`direct-send-token-gate-trace-oracle.log`,
`direct-send-token-gate-real-beam.log`, and
`{ring,gen_server,fib,parser-one-pass}-direct-send-token-gate.log`.
They remain outside Git.

The matching frame-pointer diagnostic release returns the same ring and
gen_server answers with no lost perf samples. Its SHA-256 is
`29a5eb0bd054ca89f0a0e580dc11a8bced2f3229b0c3a90f3a1e8db10640b540`.
It adds `-C force-frame-pointers=yes` and supplies caller attribution only;
the ordinary timing comparison above uses the separate unmodified release.
Ring still samples source detachment at 10.81 percent of cycles and staged
Inbox drain at 22.04 percent. No direct graph-copy caller is observed.

Source identifies the composition mismatch: `same_owner_arrival_pid` and its
arrival consumer recognize only `Routed(Local)`, while
`prepare_direct_pid_delivery_route` returns `OwnerLocal` when PID routes are
disabled. The maintained single-owner rows therefore bypass the direct
consumer before borrowing the receiver. They cannot establish that completed
direct copy is cheaper or more expensive. Correcting eligibility alone does
not qualify the complete production path.

The raw `{ring,gen-server}` profiles and caller reports use the prefix
`direct-send-token-gate-` and suffix `-frame-pointer`; the diagnostic build
record is `direct-send-token-gate-frame-pointer-build.log`. All remain outside
Git.

## Ordinary OwnerLocal delivery

The consumer now joins the original OwnerLocal arrival and Inbox authority.
It qualifies and copies the receiver graph in one stopped-peer loan, retaining
the original arrival checks, root publication, cancellation and wake ordering.
The existing real-BEAM delivery, receive, mailbox-cap and collection checks
pass. The pinned-OTP sequential trace reset differential also passes with
the integrated ordinary consumer.

The normal release SHA-256 is
`16ea200c13ce5cba5785609f50493c8e64e0b5fc43a38d08e98480ebf4a9ad9a`.
The existing CPU-2 commands interleave it with the frozen corrected-gate
release, pre-arc release and pinned OTP, without compilation or profiling.
All answers match.

| Command | Current median ms | Preceding median ms | Pre-arc median ms | OTP median ms |
| --- | ---: | ---: | ---: | ---: |
| Ring | 1,637 | 2,071 | 157 | 111 |
| Gen_server | 1,326 | 1,388 | 203 | 98 |
| Fib 35 | 239 | 243 | 98 | 139 |
| Parser, one pass | 1,437 | 1,446 | 217 | 89 |

Ring samples are 1,612/1,637/1,903 versus 2,066/2,071/2,075 ms;
gen_server samples are 1,292/1,326/1,342 versus 1,379/1,388/1,393 ms.
Their medians improve by 20.96 and 4.47 percent. Fib samples are
238/239/239 versus 242/243/246 ms; its small difference does not establish
a graph-copy benefit. Parser samples overlap at 1,426/1,437/1,445 versus
1,439/1,446/1,451 ms. No recovery row meets its ceiling, and the one-pass
parser remains a diagnostic rather than the maintained full workload.

Raw records use the `ownerlocal-direct-copy-` prefix and the command-log
suffix `-ownerlocal-direct-copy.log`, outside Git.

## Repeated native preparation during the quiet escript

A frame-pointer diagnostic attributes 60.70 percent of sampled cycles to
native product preparation, including 30.68 percent under semantic function
analysis. It is a diagnostic executable, not a qualified command-time sample.
A separate instrumented diagnostic observes repeated complete preparations
of OTP `beam_types` returning `Lowering`. The exact underlying refusal is
`UnsupportedInitialization` at head 286. That immutable admission refusal
should let the canonical scanner continue, rather than leave every hot call
eligible to repeat whole-source preparation.

The provider correction keeps inconsistent semantic failures retryable and
allocation failures distinct. A complete no-definitions observation is reused
only within the original bounded weak-generation directory; other heads of
the same generation share it, while a reloaded generation qualifies anew.
An owned product missing one head remains an entry-specific observation.
The unchanged binary differential must establish completion and correctness;
no improvement is inferred from the diagnostic counts alone.

Raw records are `binary-module-frame-pointer-callers.txt`,
`binary-module-source-preparation-outcomes.log`, and
`binary-module-exact-lowering-refusals.log`, outside Git. Instrumentation is
confined to the committed private diagnostic branch and frozen executables.

The unchanged `binary_module_matches_otp` differential now passes in 26.433
seconds, compared with the quiet prior timeout at its original 60-second
limit. The integrated send reset differential passes in 6.607 seconds. The
focused source-wide no-definitions, reload and transient-refusal laws pass.
These are affected correctness and completion observations, not a qualified
normal-release speedup campaign. The remaining broad-sweep failures are not
assumed fixed by this result. Raw affected logs are
`native-refusal-affected-laws.log` and
`native-refusal-binary-and-ownerlocal-trace.log`, outside Git.

The unmodified normal release SHA-256 is
`88751001a38f0bb6694e06cd3aac52347826d4d602a94f7fb890d84830b8b24c`.
Matched CPU-2 commands interleave this native-refusal repair with the frozen
OwnerLocal release, pre-arc release and OTP. No Cargo or profiling runs during
measurement. All answers match; the host observation is predominantly idle.

| Command | Current median ms | Preceding median ms | Pre-arc median ms | OTP median ms |
| --- | ---: | ---: | ---: | ---: |
| Ring | 1,637 | 1,616 | 159 | 112 |
| Gen_server | 1,338 | 1,324 | 204 | 97 |
| Fib 35 | 241 | 243 | 98 | 139 |
| Parser, one pass | 1,439 | 1,438 | 220 | 90 |

Current/preceding samples are ring 1,628/1,637/1,763 versus
1,614/1,616/1,641 ms; gen_server 1,310/1,338/1,347 versus
1,319/1,324/1,354 ms; fib 230/241/241 versus 241/243/246 ms; and parser
1,430/1,439/1,441 versus 1,435/1,438/1,441 ms. The samples establish no
meaningful additional command gain. The unchanged exact binary battery
completes in 19.423 seconds on the normal release under its original
60-second limit. Its nonempty probe output matches pinned OTP. This completion
observation is distinct from the matched command campaign and the earlier
60-second timeout supplies no precise speedup ratio.

Raw records use the `native-refusal-` prefix and command suffix
`-native-refusal.log`. The exact battery records use the prefix
`binary-module-native-refusal-`; all remain outside Git.

## Exercised ordinary send attribution

The existing frame-pointer diagnostic executable now observes the OwnerLocal
consumer. It returns the expected ring answer with no lost samples. This
executable includes private native refusal instrumentation and predates the
provider taxonomy repair and inline construction candidate. It qualifies
caller attribution for the exercised send boundary, not normal-release timing.

Direct send consumes 12.11 percent of sampled cycles inclusively, with
8.34 percent under graph-copy preparation. Flat samples attribute 11.55 percent
to ArcSwap terminal-liveness reads reached through PID projection, and another
5.03 percent to PID projection itself. These are distinct self samples.
The liveness read rejects a terminal VM; it does not resolve a changing node
name. Caller chains span original seat validation, Action preadmission, peer
withdrawal and system-drain predicates. Copy-recipe reconstruction remains
incidental to the writer interface, but this profile does not select it as
the next dominant design cut.

The structural candidate is a complete Store discovery and claim operation:
negative classification inside an existing qualified seat borrow need not
re-enter every external PID adapter. Actual claims, restoration and publication
still need their original directory and lifecycle qualification. Consolidation
requires proving where each borrow ends and where concurrent change is
possible. Removing PID checks globally or keeping a second identity authority
would not preserve the current contract. Neither sampled share alone explains
the remaining command-time gap.

Raw profiles and reports use `ownerlocal-active-ring-`, outside Git.

## Inline fitting construction candidate

Ordinary cons and tuple dispatch now forwards its original current heap
lender to the existing canonical nonmoving writer. It shares preparation with
stopped fallback, publishes destination and nonce once, and preserves the
original paid debit on success and exact unpaid budget on preparation refusal.
Capacity and image misses retain the original owning request and promotion.
No second heap, writer or root authority is introduced.

The affected process and interpreter library check passes. Existing real-BEAM
self-GC, root observation, list/tuple and destination differential checks pass,
as does strict affected library clippy. Capacity misses still attempt fitting preparation again
at stopped settlement, a safe efficiency limitation. Raw logs are
`dispatcher-fitting-construction-check.log`,
`dispatcher-fitting-construction-real-beam.log`, and
`structural-boundaries-affected-clippy.log`, outside Git.

The normal-release SHA-256 is
`2bf096e1f5746c7308e1f743207f04de98636b7b6d8d95d9ae8e35b4cd89a1f0`.
Existing CPU-2 commands interleave it with the frozen native-refusal release,
pre-arc release and OTP, without compilation or profiling. All answers match.

| Command | Current median ms | Preceding median ms | Pre-arc median ms | OTP median ms |
| --- | ---: | ---: | ---: | ---: |
| Ring | 1,584 | 1,619 | 159 | 111 |
| Gen_server | 1,296 | 1,336 | 205 | 98 |
| Fib 35 | 243 | 236 | 99 | 138 |
| Parser, one pass | 1,426 | 1,441 | 216 | 89 |

Current/preceding samples are ring 1,582/1,584/1,758 versus
1,616/1,619/1,641 ms; gen_server 1,293/1,296/1,319 versus
1,326/1,336/1,339 ms; fib 242/243/249 versus 229/236/244 ms; and parser
1,418/1,426/1,431 versus 1,435/1,441/1,445 ms. Gen_server and parser
medians improve by 2.99 and 1.04 percent. Ring and fib samples overlap.
The small changes do not qualify any recovery row or accept the maintained
full parser. Raw records use `dispatcher-fitting-` and command suffix
`-dispatcher-fitting.log`, outside Git.

The identity audit finds that actual ordinary Scheduler execution excludes
identity terminalization: the original identity runtime owner outlives kernel,
environment and I/O teardown. Generic term leases and heap scopes retain only
the domain and do not prove that lifetime. A complete consumer cut must lend
the original runtime owner into purpose-bound identity and directory projection,
while retaining generic observer checks and independent fresh route, process
death and term-publication validation. No global liveness flag or cached node
snapshot supplies that proof.

The runtime-owner borrow candidate compiles in the affected scheduler library.
Its exact-domain identity law passes and retains terminal fallback for generic
observers. Scheduler compilation reports an unused observer-only route wrapper;
the pending physical-movement integration also consumes that wrapper. Affected
real-BEAM send, current collection, root observation and resident Action retry
checks pass, including their retained pinned-OTP probes. Release attribution
remains pending, so the candidate has no performance claim. Raw records are
`runtime-owner-sched-check.log`, `runtime-owner-identity-law.log` and
`runtime-owner-affected-beam.log`.

The repaired native admission path also passes the original binary, Unicode,
address parsing, DST/large-year, time/calendar/OS and filename differentials
under unchanged limits. The affected batch runs all failures rather than
stopping early. Binary completes in 26.293 seconds, Unicode in 17.597,
address parsing in 10.174, DST/large-year in 14.817, time/calendar/OS in
51.707 and filename in 77.273. The earlier broad sweep still has unqualified
Elixir protocol, flatbody memory, ETS advanced, IEx completion, Mnesia, xmerl
and TLS receive failures; passing this batch does not accept those behaviors
or replace final integrated checks. The external record is
`native-refusal-compiler-failure-batch.log`.

## Runtime-owner borrow release comparison

The normal ordinary-default release SHA-256 is
`a89b9c56ff0224b721b9e4f42529883f0c3ed381c5d13619b10291fea799ecd5`.
The existing CPU-2 interleaved commands compare it with the frozen fitting
dispatcher control, qualified pre-arc release and pinned OTP. No builds or
profiles run during timing, and the host monitor reports 96 to 97 percent
idle in the final samples. All answers match.

| Command | Current median ms | Preceding median ms | Pre-arc median ms | OTP median ms |
| --- | ---: | ---: | ---: | ---: |
| Ring | 1,568 | 1,591 | 159 | 111 |
| Gen_server | 1,274 | 1,308 | 204 | 98 |
| Fib 35 | 239 | 239 | 97 | 138 |
| Parser, one pass | 1,435 | 1,427 | 215 | 89 |

Current/preceding samples are ring 1,566/1,568/1,779 versus
1,571/1,591/1,629 ms; gen_server 1,263/1,274/1,292 versus
1,308/1,308/1,312 ms; fib 237/239/249 versus 229/239/246 ms; and parser
1,430/1,435/1,438 versus 1,414/1,427/1,430 ms. Gen_server improves by
2.60 percent. Ring and fib overlap, and parser establishes no improvement.
No maintained recovery row reaches its ceiling; the one-pass diagnostic
does not qualify the full parser. The external records use `runtime-owner-`
and command suffix `-runtime-owner.log`.

A longer diagnostic runs the same committed ring fixture with 1,000 processes
and 1,000,000 hops. The ordinary executable supplies valid flat samples, but
its native Rust frames do not unwind sufficiently for caller attribution.
A separate same-source release with `force-frame-pointers=yes` returns 1,000
and records 13,722 samples with none lost. Its SHA-256 is
`ed798a01dc4dafa2fe454cf375a45d369531f08ed889b0a2cadbd859e4418cce`.
Profiling uses `cycles:u`, 999 Hz, CPU 2 and frame-pointer caller chains.
This executable supplies diagnosis only, not the command-time comparison.

Dispatcher execution has 17.30 percent inclusive samples, send settlement
17.78 percent, system completion 18.34 percent, staged resident drain 13.65
percent and direct graph preparation 8.14 percent. These parent and child
shares overlap. PID projection retains 12.93 percent inclusive samples;
ordinary system and generic lease adapters still perform observer checks.
The new scoped owner borrow does not qualify every system operation.

Three distinct libc copy leaves account for 11.94 percent of self samples.
Disassembly identifies a 6,784-byte packet move before the canonical send
consumer and repeated 2,272-byte driver-result moves. These are runtime
operation carriers, not the token tuple's graph copy. The profile does not
assign all libc copy work to those particular sites, and does not select
blanket boxing or weaker ownership checks. The original RunLease already
survives same-slot internal settlement; dispatcher contexts and packets,
rather than a fresh lease per internal request, cross those boundaries.

The external records use `runtime-owner-ring-frame-pointer-`, with separate
flat, inclusive and caller reports, and `runtime-owner-*-packet-assembly.txt`.

## Integrated copied-front and physical-owner checks

The reviewed OwnerLocal copied-front candidate passes the affected real-BEAM
send, receiver collection, root observation and retained Action retry laws.
The receive/call trace and taskless fallback batch also passes, as does the
original process Inbox invisible-root and stale-slot law. External records are
`front-publication-affected-beam.log`, `front-publication-trace-beam.log` and
`front-publication-root-row-law.log`.

The original physical-owner movement series is integrated with the lexical
runtime-owner borrow and copied-front candidate. The affected movement,
timer, distribution and recipient-identity batch passes. Its new causal law
observes publication before Action folding only for the exact newly accepted
FIFO front; an older accepted row retains the ordinary drain. Both outcomes
retain original Action and receiver root custody. The external record is
`integrated-front-physical-affected-recheck.log`. This establishes affected
correctness, not useful scheduler scaling, a CPU gain or final acceptance.

## Integrated front and physical-owner release comparison

The ordinary-default release source is the integrated copied-front and
physical-owner series with its affected correctness checks and dead lifecycle
adapter deletion. Its SHA-256 is
`ab79ff8bcbfeaf22d98faffa7ef408dc16686e0fc99bb33a5fe9733c12921109`.
It has no extra Rust flags or PGO. The existing CPU-2 interleaved commands run
without builds or profiles, with the host monitor reporting 96 to 97 percent
idle in the final samples. All answers match.

| Command | Current median ms | Owner-borrow median ms | Pre-arc median ms | OTP median ms |
| --- | ---: | ---: | ---: | ---: |
| Ring | 1,677 | 1,592 | 160 | 111 |
| Gen_server | 1,347 | 1,302 | 211 | 98 |
| Fib 35 | 254 | 240 | 97 | 139 |
| Parser, one pass | 1,449 | 1,433 | 216 | 90 |

Current/control samples are ring 1,667/1,677/1,853 versus
1,562/1,592/1,622 ms; gen_server 1,338/1,347/1,350 versus
1,295/1,302/1,309 ms; fib 253/254/257 versus 229/240/247 ms; and parser
1,444/1,449/1,450 versus 1,422/1,433/1,438 ms. The ring median increases by
5.34 percent and gen_server by 3.46 percent. Fib and parser also establish
no gain. These results compare the integrated series, not an isolated front
publication change. No recovery row reaches its ceiling and no performance
acceptance follows. The complete borrowed Dispatcher send cut must remove
its actual request/result transfers before claiming a structural benefit.

The external records use `integrated-front-physical-`, with command logs
ending in `-integrated-front-physical.log`. Strict scheduler library clippy
also passes in `integrated-front-physical-lib-clippy.log`.

## Remaining CLI failure batch after native admission repair

The seven previously unresolved CLI failures all pass in one serialized
nextest batch that reports every failure and retains the original deadlines.
Protocol consolidation completes in 63.440 seconds, flat-body memory in
38.733, ETS advanced in 94.668, IEx listing in 22.842, Mnesia advanced in
99.144, xmerl in 19.370 and TLS close/receive in 102.414 seconds. The external
record is `integrated-remaining-cli-failure-batch.log`. This clears the affected
quiet-host cases; final workspace acceptance still needs the integrated sweep.
The earlier full-sweep timeouts do not establish incorrect result semantics or
an observed flat-body RSS violation.

Source review also distinguishes the next borrowed-send cut's workload
coverage. Ring's hot direct-PID Send opcode qualifies. The maintained
gen_server request instead uses finite-timeout `send/3` with `[noconnect]`,
and its reply targets a monitor alias. Both remain on owning settlement.
The request can retain its canonical option and completion preparation in
the borrowed path. An alias reply must retain alias-signal custody and receiver
signal order; resolving it to an ordinary PID message would bypass alias
deactivation semantics. A ring result therefore cannot establish gen_server
recovery.

## Refreshed current application measurement

The frozen ordinary integrated release used by the preceding command-time
comparison also runs the existing Mix sampler with one scheduler, CPU 2 and
three alternating paired rounds against pinned OTP. No builds or profiles
run concurrently; the final host samples are 96 to 97 percent idle. Rebuild
samples are 66.619/66.403/66.743 seconds and no-op samples are
6.162/6.174/6.169 seconds. Pinned OTP rebuild samples are
0.362/0.357/0.362 seconds and no-op samples are 0.226/0.229/0.229 seconds.
Every rebuild produces the exact reference artifact set and every no-op
compiles zero sources and preserves its preceding manifest.

Current medians are 66.619 and 6.169 seconds. Qualified pre-arc recovery
ceilings remain 4.539 and 1.078 seconds, leaving ratios of 14.68 and 5.72.
The earlier 72.079/6.680-second selected campaign predates intervening
implementation changes; this measurement does not isolate native refusal
repair or any individual cut. It establishes that the current application
gap remains large despite the cleared compiler differentials. The external
records are `integrated-current-macro.log` and
`integrated-current-macro-host-vmstat.log`.

## Structural application caller diagnostic

The existing Mix harness runs one paired round on CPU 2 with the frozen
runtime-owner frame-pointer diagnostic. This source includes corrected native
refusal admission, but precedes the integrated front-publication, physical-owner
and borrowed Dispatcher sends. Its executable identity is recorded above; this
is not a current-tip measurement. Profiling uses user cycles at 199 Hz with
frame-pointer caller chains, without concurrent builds. Rebuild and no-op pass
the unchanged artifact-set and manifest-preservation checks. Their profiled
times are diagnostic only and do not replace the qualified command-time rows.

Rebuild attributes 26.97 percent of self samples to `rewrite_execution_word`.
Its callers place 26.39 percent beneath `initialize_relocated_direct_space`,
including 19.69 percent beneath `install_prepared_term_build` and the running
stateless BIF result builder. No-op attributes 19.56 percent self samples to
the same rewriting function, chiefly beneath multi-Fragment replacement and
persistent-term settlement. Neither profile loses samples. These nested caller
shares must not be added to their leaf self shares.

Live source confirms that `prepare_term_build_candidate` prepares a stopped
replacement, initializes relocated young and old spaces and rewrites roots and
descriptors. It does so even when its capacity calculation retains the current
capacities. This identifies a substantial construction boundary to investigate:
which result producers can use existing nonmoving destination writers while
preserving typed-record admission, alias semantics and source-preserving refusal?
The profiled installer already attempts nonmoving append before replacement,
as does current source. This is an observed fallback cost, not evidence that
append-first dispatch is missing. The next attribution must distinguish vacant
word and slot capacity from record-byte capacity, excluded node shapes and
active-writable alias constraints.
It does not establish that all sampled replacements fit those writers or that
removing this work alone closes the application gap. Raw profiles and reports
use `structural-current-macro-` under the existing external scratch directory.

## Complete borrowed Dispatcher send comparison

The ordinary release now includes the complete direct-PID Opcode send consumer,
retaining the original Dispatcher and process heap lender through the original
owner-local publication transaction. The existing affected real-BEAM send, GC,
root and retry batch passes, as do strict process, interpreter and scheduler
library lints. The separately frozen non-tail `send/3` extension is absent.

The existing CPU-2 interleaved sampler runs three rounds against the adjacent
integrated front/physical-owner release, reconstructed pre-arc default and
pinned OTP. No build or profiler runs concurrently; host samples remain at
least 96 percent idle. Every command returns the same expected answer.

| Command | Borrowed send ms | Adjacent control ms | Pre-arc ms | OTP ms |
| --- | ---: | ---: | ---: | ---: |
| Ring, 1,000 processes and 100,000 hops | 1,260 | 1,664 | 159 | 112 |
| Gen_server, 10,000 calls | 1,366 | 1,347 | 206 | 100 |

Ring samples are 1,246/1,260/1,374 milliseconds versus
1,653/1,664/1,682 milliseconds. Its median improves by 24.28 percent, while
remaining 7.88 times the qualified recovery ceiling. Gen_server samples are
1,352/1,366/1,366 milliseconds versus 1,341/1,347/1,351 milliseconds; this
establishes no benefit and a 1.41 percent increase. Its finite-timeout request
and alias reply remain outside the exercised borrowed consumer. No recovery
row meets its ceiling, and these observations do not isolate required graph
copying from all remaining publication work.

The frozen executable has SHA-256
`53e9708eb86add229fd223c832d7f17594ae836eee2e2a604f9cc229ba5801e0`.
It uses the ordinary release profile without PGO or extra compiler flags.
External source, build, command and host records use
`borrowed-dispatcher-send-` under the existing scratch directory.

## Bounded construction fallback attribution

One existing Mix rebuild/no-op round observes the original prepared-build
replacement decision through a private direct-crate diagnostic. Admission,
writer selection and refusal are unchanged. The feature logs bounded initial
detail and power-of-two snapshots, then is deleted. The normal release frozen
above remains the performance control; diagnostic command times are not
qualified measurements. The sampler passes its unchanged artifact-set and
manifest-preservation checks.

At the latest rebuild snapshot, 8,192 replacements include 7,718 physically
fitting unsupported builds, 119 young-word misses and 355 cold-slot misses.
There are no typed-byte misses, unexpected supported fits or tuple-update
recipes in that snapshot. Float appears in 7,013 recipes. Between the 4,096
and 8,192 snapshots, every added replacement contains Float, while word and
slot misses do not increase. The unsupported-fitting prefix extent rises
from 329,895,687 to 744,562,490 existing young/old words over that interval.
These cumulative extents measure rewritten source size, not sampled CPU cost.
Family flags can overlap; this does not establish that every Float-bearing
recipe becomes eligible after admitting Float alone.

The no-op's latest 512-replacement snapshot instead has 142 unsupported fits,
83 word misses and 287 slot misses, with only six Float-bearing recipes. Its
unsupported-fitting source extent is 1,425,922 words. No-op therefore needs
separate attribution; a rebuild Float correction cannot be assumed to recover
that control. These are bounded snapshots, not final process totals.

Live source already seals Float as a cold descriptor and the canonical tail
commit supports the float descriptor input. The missing eligibility, record
layout and staging join force whole-owner replacement for physically fitting
float results. The selected correction uses that original writer and retains
all rejection and moving fallback rules. Raw diagnostic build, identity,
sampler and stderr records use `term-build-replacement-diagnostic-` outside Git.

## Same-child native tail attribution

The frozen ordinary borrowed-send executable runs the maintained zero-parent
tail-chain input of 100,000,000. An owned-child debugger stops at the current
selected invocation call, records the actual entry and body addresses and
their anonymous executable mapping, then resumes that same inferior under
user-cycle sampling at 999 Hz on CPU 2. The normal result is 100,000,000. Both
debugger and sampler terminate; the flushed profile contains 246 samples and
reports no lost events. Sampling starts at first native entry and includes the
remaining execution and exit. Debugger stops and sample attachment make this
an attribution diagnostic, not a qualified timing or counter result.

Period-weighted leaf attribution places 28.77 percent in the body-address
portion of the captured mapping, 0.51 percent in its entry adapter/remainder
and 70.72 percent outside that selected text. Distinct named outside leaves
include ArcSwap local-node access at 12.39 percent and trace-lifecycle request
at 11.91 percent. These are self shares, not nested caller shares. Unnamed
outside samples and exit work remain outside the selected-text classification;
the full outside share is not assigned to a particular Rust bridge.

Source shows that the trace coordinator's ordinary request query acquires its
state mutex even in Open phase. The scheduler makes separate observations
before owner transfer service, ordinary ingress and process selection; work
between them prevents treating them as one immutable query. Notification debt
cannot substitute for phase because flushing debt may leave exclusion active.
The selected correction makes the original sole phase atomic, with transitions
still mutex serialized and active queries freshly joining generation under
the lock. Admission, acknowledgements, cancellation, takeover and publication
remain with their original authority. It does not change reduction budgets or
native epoch checks. Raw capture, maps, profile and leaf records use
`tail-same-child-` outside Git.

## Integrated construction and trace-phase release

The next ordinary release combines fitting finite Float construction, ready
non-tail PID send/3 in the original Dispatcher and the sole atomic trace phase.
Its affected qualification passes: term ownership laws, pinned-OTP numeric
operations, send/root/retry behavior, lifecycle laws and real-BEAM trace
behavior. Strict owning-library lints also pass. Source remains fixed during
measurement. The binary uses the normal release profile, no diagnostic
features, PGO or extra compiler flags, with SHA-256
`66a34ceaaa29df8cf95db52140e0bdd1af490f0f9ba589e3a17adf3aa3f42802`.

The existing CPU-2 command sampler interleaves three rounds with the adjacent
borrowed-Dispatcher executable, reconstructed pre-arc default and pinned OTP.
No build or profiler runs concurrently; host samples remain at least 95 percent
idle. All answers match.

| Command | Candidate ms | Adjacent ms | Pre-arc ms | OTP ms |
| --- | ---: | ---: | ---: | ---: |
| Fib 35 | 252 | 256 | 96 | 139 |
| Mutual recursion | 160 | 163 | 63 | 100 |
| Tail chain | 297 | 299 | 156 | 192 |
| Ring | 1,254 | 1,253 | 159 | 111 |
| Gen_server | 1,301 | 1,357 | 205 | 98 |

Gen_server candidate samples are 1,290/1,301/1,307 milliseconds versus
1,345/1,357/1,381 milliseconds, a 4.13 percent median improvement. Ring samples
are 1,254/1,254/1,262 versus 1,247/1,253/1,254 milliseconds. Native command
samples overlap their adjacent controls; fib's first candidate sample is
335 milliseconds versus later 250/252. No ring or native command gain is
established. These observations cannot assign a gain to any one component.

The existing Mix sampler then runs three alternating paired rounds on CPU 2
with one scheduler. DREAM rebuild samples are 45.945/46.060/46.005 seconds;
OTP samples are 0.371/0.358/0.360 seconds. DREAM no-op samples are
6.130/6.111/6.100 seconds; OTP samples are 0.228/0.232/0.229 seconds. All
rebuilds reproduce the reference artifact names and module set. Every no-op
compiles zero source and preserves its preceding subject's exact hashes.
The boot proxy remains a different subject and is not subtracted.

Rebuild falls from the earlier normal release campaign's 66.619 seconds to
46.005 seconds, or 30.94 percent. That control precedes the borrowed Opcode
send as well as this combined cut, so this is not an isolated Float comparison.
No-op changes from 6.169 to 6.111 seconds and establishes no substantial gain.
The rebuild result supports whole-heap construction as a material structural
cost, but remains 10.14 times its recovery ceiling. Fresh remaining application
attribution takes priority over extending more small scalar shortcuts.
No recovery row meets its ceiling. Raw identities, builds, commands, samples
and host records use `float-trace-phase-` in the existing external directory.

One further existing Mix round profiles that same normal executable with
199-Hz user-cycle leaf sampling. All artifact and no-op checks pass and no
lost samples are reported. This capture has no call graph; it supplies current
self attribution, not exact callers or qualified command times. Heap-word
rewriting has 10.15 percent of rebuild samples and 18.30 percent of no-op
samples. It remains the largest named leaf, while rebuild's share is much
smaller than the earlier diagnostic's 26.97 percent. Differences in source,
compiler flags and sampled denominators prevent treating those shares as an
isolated CPU saving. The remaining rebuild gap cannot be explained by removing
that leaf alone. General dispatch, allocation ownership, slot execution and
semantic operation boundaries remain distributed across the profile. Raw
captures and reports use `float-trace-phase-profile-` outside Git.

### Current construction callers and quantum integration

A frame-pointer diagnostic build of the same construction source runs the
existing paired Mix round with 199-Hz user-cycle sampling. Artifact and no-op
checks pass without lost samples. Frame pointers are enabled only for caller
attribution; these observations supply no replacement command-time result.
Heap rewriting accounts for 10.78 percent of rebuild self samples and 18.31
percent of no-op self samples. Its no-op callers include persistent-term
result settlement (9.47 percent) and ETS settlement (4.13 percent). Both use
the existing fused ImportedTermBuild path, not map snapshot construction.
Rebuild also reaches this boundary through file trap returns. The next cut
therefore joins fitting imports and generated results in one canonical tail
transaction, preserving retained-graph validation. Inclusive parent shares
include descendants and are not independent removable costs. Raw captures
and reports use `float-trace-phase-frame-callers-` outside Git.

The integrated tokenless receive and retained native quantum changes pass
the focused process/native laws and affected real-BEAM receive, send,
monitor and cross-scheduler checks. Native control retirement occurs after
the original source loan ends; yield resumes retain the same quantum until
ordinary schedule-out. These checks establish affected behavior, not a
performance gain or broad candidate acceptance. Normal release measurements
of the integrated changes remain pending.

The fitting ImportedTermBuild cut passes its compound alias, envelope,
identity-provenance, refusal and fault laws, strict owning-library clippy,
and affected persistent-term, ETS and file-return real-BEAM checks. The
existing replacement path still handles unsupported generated families and
capacity misses. Retained graph validation remains mandatory; the cut avoids
replacement and rewriting unchanged coordinates when the combined import
and result fit. This is correctness qualification, not measured recovery.

### Integrated receive, native quantum and imported result measurement

The integrated source builds in ordinary release without diagnostic features
or compiler flags. Its frozen executable SHA-256 is
`47d119d7ad21063589e60c47ba22f6d0479210d61c44511631ff6613aca87fda`.
Existing command harnesses run three interleaved CPU-2 rounds against the
adjacent Float/send/trace-phase normal release, pre-arc DREAM and pinned OTP.
All answers agree; host samples show at least 96 percent idle.

| Command | Integrated median ms | Adjacent median ms | Pre-arc ms | OTP ms |
| --- | ---: | ---: | ---: | ---: |
| Fib | 229 | 257 | 96 | 138 |
| Mutual | 156 | 140 | 64 | 99 |
| Tail | 253 | 296 | 156 | 191 |
| Ring | 1,148 | 1,261 | 159 | 112 |
| Gen_server | 1,286 | 1,285 | 203 | 98 |

Fib samples are 224/229/298 versus 252/257/318 milliseconds; the first
round is high for both. Tail samples are 252/253/254 versus 290/296/300;
ring is 1,145/1,148/1,157 versus 1,254/1,261/1,267. Tail improves 14.53
percent and ring 8.96 percent. Gen_server samples overlap. The apparent
mutual regression does not reproduce in five further interleaved rounds:
integrated samples are 154/156/158/185/196 versus 159/160/161/167/193.
The repeat establishes timing variation, not a mutual improvement or a
repeatable regression. Its pre-arc and OTP medians are 63 and 100 ms.

The existing paired Mix harness runs three CPU-2 rounds with one scheduler.
Integrated rebuild samples are 43.987/43.781/43.939 seconds and no-op
samples are 4.746/4.742/4.734. Pinned OTP rebuild samples are
0.362/0.366/0.354 and no-op samples are 0.227/0.226/0.230. Every rebuild
matches the reference artifact set and module names; every no-op compiles
zero source and preserves its preceding subject's exact hashes. Host idle
stays at least 95 percent. Against the preceding qualified campaign,
rebuild improves 4.49 percent and no-op 22.40 percent. The boot proxy
remains a different subject and is not subtracted.

No recovery row meets its ceiling. The larger no-op gain supports removing
fused result replacement, but this combined measurement does not isolate a
single edit. Required retained graph validation and unsupported generated
families remain; their remaining costs need current attribution. Raw build,
identity, samples and host records use `receive-native-import-` outside Git.

A further existing Mix round profiles the same frozen normal executable with
199-Hz user-cycle leaf sampling. Artifact and no-op checks pass with no lost
samples. Rewriting accounts for 6.17 percent of rebuild self samples and 2.94
percent of no-op, compared with 10.15 and 18.30 percent in the preceding
normal-source capture. These are sampled shares, not isolated saved cycles.
The large no-op decrease agrees with the wall-time result and means rewriting
is no longer its dominant named leaf. Origin-index admission and removal,
dispatch and graph work remain distributed costs. Inclusive attribution or
removing one more small leaf cannot establish recovery of the remaining gap.
Raw captures and reports use `receive-native-import-profile-` outside Git.

### Integrated correctness diagnosis

The receive, retained native quantum and imported-result composition runs
the existing integrated gate and workspace nextest before further performance
cuts. Nextest collects every result: 8,894 pass, six fail and one times out
among 8,901 executed tests, with 107 skipped by the existing configuration.
Its execution takes 1,282 seconds. This is the ordinary optimized test profile,
not a release performance measurement or final preflight acceptance.

The gate fails formatting, Float refusal-law lints and the native-only SDK
composition. The repairs align the existing peer helpers with their actual
feature consumers and retain the same law assertions. The routing failures
share an absent optional dist-event transport: direct link, monitor and
demonitor events never reach their existing directory-qualified ingress
producer. The correction preserves recipient-home folding. The fused literal
GC law incorrectly assumes its small input must replace the owner after
fitting import activation; its corrected input forces actual growth while
retaining the hard root-rewrite and once-only publication assertions.

The long-sort interleaving test times out, the time/calendar escript reaches
its unchanged deadline, and the socket-support escript fails before emitting
its contract result. The latter stack identifies `epp:epp_request/1` at its
`erlang:monitor(process, Epp)` call, but does not establish the underlying
allocation or admission refusal. These probes require isolated reproduction;
neither their oracles nor their deadlines change. Further checks run the
failed stages and affected laws directly. Raw logs use
`receive-native-import-` and `integrated-red-` outside Git.

The failed gate stages now pass directly, including the supported SDK consumer
compositions. The directory-routed relationship laws and forced-growth literal
rewrite law pass. Isolated socket support passes, so its earlier startup
`system_limit` is recorded as nonreproducing rather than proved fixed. Sort and
calendar initially reproduce their original timeouts on an otherwise quiet host.

A bounded sort capture attributes 94.77 percent of user-cycle samples to queue
iterator folding, with no lost samples. Debug readiness queries reconcile the
signal count by scanning every message; signal scanners also rewalk the full
message prefix. The fixture's growing tick mailbox therefore makes diagnostic
work quadratic. Constant-time bounds remain in ordinary debug execution, while
one mixed mutation law reconciles the exact count and signal-free prefix across
enqueue, take, restore and removal. Release algorithms are unchanged.

The combined candidate also removes retained graph validation from fitting
imports, completes eligible same-owner send disposition during the original
peer withdrawal, and reuses empty stateless operation buffers. Incoming graph
qualification, complete moving validation, trace and incident fallback, and
original rollback allocation identity remain required. The selected term laws,
BIF cancellation and yielding rollback laws, and mailbox, queue, send-order and
receive-tracing laws pass. The existing send and Action oracles pass as well.
The original sort now completes in 40.942 seconds instead of timing out at
180 seconds; socket support completes in 21.069 seconds. Calendar still reaches
its 60-second deadline before emitting output. These are affected optimized
test-profile results, not a release performance claim or final acceptance.

A live calendar-child capture has no lost samples and distributed copying,
semantic term and dispatch work; the sort's queue iterator is not its hotspot.
Further attribution must locate its actual execution phase. Normal release
measurement of the combined structural cut remains pending. Raw affected logs
and captures use `published-prefix-`, `peer-vacant-`, `inbox-peer-`,
`structural-cut-` and `calendar-live-` outside Git.

### Structural cut release outcome

The frozen ordinary release uses no diagnostic or PGO flags. Affected strict
all-target clippy and formatting pass. Three CPU-2 interleaved command rounds
compare it with the adjacent frozen receive/native/import control, pre-arc
DREAM and pinned OTP. Ring medians are 1.039/1.158 seconds for candidate/control,
a 10.3 percent gain; gen_server medians are 1.254/1.305 seconds, a 3.9 percent
gain. Mutual recursion is 0.155/0.155 seconds and tail is 0.251/0.250 seconds.
A short five-round fib repeat resolves initial variation: candidate/control
medians are 0.225/0.228 seconds and minima 0.223/0.214 seconds. It establishes
no useful fib gain. All compared answers match. Host idle remains at least
95 percent during the command campaign.

The existing paired Mix harness runs three CPU-2 rounds with one scheduler.
Candidate rebuild samples are 43.890/43.958/43.923 seconds and no-op samples
4.896/4.904/4.897. OTP rebuild samples are 0.357/0.372/0.360 seconds and no-op
0.229/0.227/0.230. Rebuilds produce the exact reference artifact names and
module set; no-ops compile zero sources and preserve their preceding hashes.
DREAM and OTP BEAM hashes are not required to be identical. Host idle remains
at least 96 percent. Rebuild is unchanged against the preceding qualified
43.939-second campaign, while no-op is slightly slower than 4.742 seconds.
No recovery row meets its ceiling. This combined cut improves messaging but
does not remove the compiler bottleneck.

The existing Return trace on the unchanged calendar driver confirms actual
OTP compiler type analysis before the first user result. Its default escript
mode compiles the source. The timeout therefore belongs with compiler
execution rather than Gregorian arithmetic or later shell commands. One
normal-release DWARF caller capture loses samples and fails to recover useful
inclusive callers; it is rejected as caller attribution, without assigning
its nested shares to a cause. Raw release identity, command and Mix records
use `structural-cut-` outside Git. The bounded diagnostic remains external;
no generated evidence enters repository history.

The existing frame-pointer diagnostic method recovers callers on the same
source without lost samples. A bounded compiler capture records 6,724 samples
in about one MiB. It uses a separate diagnostic executable and establishes no
qualified wall-time result. Inclusive shares are 23.37 percent under
`Dispatcher::run`, 14.16 percent under map-update semantic pairs, 7.49 percent
under running map-element settlement, 7.10 percent under map-update settlement,
and 3.56 percent under selected equality. Nested shares must not be added.
This identifies complete map-operation and slot-transition boundaries as
practical structural targets; it does not justify attributing the entire gap
to one weak-owner check or copying leaf. Diagnostic identity and callers use
`structural-cut-frame-` and `compiler-frame-` outside Git.

### Cold migration-home release outcome

Exact diagnostic caller attribution locates the dominant large copy after
`service_offline_owner_transfers`: taking the inline migration home moves
109 KiB even when no migration exists. Keeping that sole cold owner boxed
removes the unconditional copy in the frozen normal executable. Actual
transfer custody and its original rollback protocol remain unchanged. The
existing movement, scheduler online/offline, queue and send-order batch passes.
Large cold stack probes remain, but their runtime share is unestablished;
this evidence does not select another speculative layout change.

The frozen ordinary release has no diagnostic or PGO flags and SHA-256
`acf9bbe98e8d3c7b2ec4ffc944ebfce06212e8d2c3d864510a097ae23f097ff1`.
Three CPU-2 rounds interleave it with the adjacent structural-cut control,
pre-arc DREAM and pinned OTP. All answers match.

| Command | Current median ms | Adjacent median ms | Pre-arc median ms | OTP median ms |
| --- | ---: | ---: | ---: | ---: |
| Fib 35 | 220 | 228 | 99 | 137 |
| Mutual recursion | 151 | 152 | 64 | 100 |
| Tail chain | 240 | 249 | 156 | 191 |
| Ring | 1,003 | 1,030 | 161 | 110 |
| Gen_server | 1,247 | 1,247 | 203 | 98 |

Ring and tail medians decrease by 2.6 and 3.6 percent. Fib samples include
284 and 257 ms outliers for candidate and control; no large numeric gain
follows. Gen_server is unchanged. The existing three-round paired Mix harness
records rebuild samples 43.000/43.066/43.089 seconds and no-op samples
4.832/4.860/4.819. Pinned OTP records 0.372/0.374/0.357 and
0.231/0.228/0.228 seconds. Rebuild artifact sets match and every no-op
preserves its preceding manifest without compiling sources. These Mix
medians are slightly below the preceding qualified campaign, without an
interleaved adjacent DREAM control; they do not isolate that difference.

No recovery row meets its ceiling. The next complete map-lookup cut is
separately committed and remains unqualified by this frozen measurement.
External records use `cold-migration-home-` and row-specific
`-cold-migration-home.log` names. No raw evidence is committed.

### Lexical map-lookup affected qualification

Ordinary fitting GetMapElements now advances and publishes through the
original Dispatcher lender. The canonical installer and per-pair publication
schedule remain shared with the kernel path. Moving misses restore the exact
selection to its inventoried holder. Escaped source-free progress is consumed
once, without repeated semantic advancement or debit. Successful publication
reloads both loop-local instruction position and reduction budget.

The existing pinned-OTP lookup and tuple-key differentials pass, including
partial misses, X/Y aliases, HAMT inputs and activated literals. The existing
invalid multi-pair alias validator and base-debit law also pass. Strict
all-target clippy for interpreter, process and scheduler passes after
documenting the intentionally inline move-only semantic admission. Workspace
formatting passes. External records use `lexical-get-map-elements-`.
This qualifies affected behavior, not release speed or final acceptance.

### Lexical map-lookup release outcome

The frozen ordinary executable has SHA-256
`71ecbc1856146bd9335a868cda56cdbf5dac93b8c6665b018696677cffae4b74`,
without diagnostic or PGO flags. The existing CPU-2 three-round interleaved
command campaign compares it with the adjacent cold-home executable, pre-arc
DREAM and pinned OTP. All answers match. Current/adjacent medians in ms are
fib 220/221, mutual 154/153, tail 244/243, ring 1,009/990 and
gen_server 1,254/1,248. These establish no useful gain.

The existing three-round paired Mix harness records DREAM rebuild samples
43.336/43.396/43.346 seconds and no-op samples 4.853/4.835/4.843. OTP
records 0.373/0.356/0.358 and 0.228/0.226/0.230. All artifact-set and
no-op preservation checks pass. Rebuild is slightly above the preceding
43.066-second campaign, and no-op is effectively unchanged. No recovery
row meets its ceiling; this result does not accept the performance change.

The shared map-lookup settlement profiled earlier also serves map-query BIFs,
whereas this lexical cut admits only GetMapElements opcodes. The function
share alone does not establish coverage of compiler hot operations. Recheck
the actual producer family before another fitting-operation switch. External
records use `lexical-get-map-elements-` and row-specific command names.

The unchanged calendar driver completes on this frozen normal release in
39.838 seconds, with its full output. The original optimized-test differential
also passes in 54.179 seconds under its unchanged 60-second deadline. This
clears that reproduced failure, without isolating the responsible cut or
accepting the wider compiler performance gap. External records are
`lexical-get-map-elements-calendar-law.log` and the corresponding frozen
driver stdout, stderr and exit files.

Pinned compiler source distinguishes the next producer families: dynamic
map updates in `beam_types` become associative/exact opcodes through
`beam_ssa_codegen`. Explicit `map_get` and folded `maps:get/2` retain BIF
lookup completion. Typed `maps:put/3` can become a map-update opcode;
untyped calls retain the BIF path. This establishes real opcode-update
callers, not their dynamic share of the earlier inclusive profile.

### Lexical map-update affected qualification

The integrated associative/exact opcode candidate retains a capacity miss
in its original map holder, including the existing boxed local roots and
publication-bound point receipt. Complete inventory visits these slots and
whole-owner custody moves that same allocation. Kernel settlement consumes
produced progress once; stale publication recovers promotion and reprepares
only the point. Fitting publication uses the original cursor and destination.

The existing adjacent overlay-order and flat-promotion/GC pinned-OTP laws
pass. Strict all-target clippy for GC, interpreter, process and scheduler
passes after correcting root visitation's retained inventory lifetime and
matching the existing promotion-restoration style. Formatting passes before
the equivalent style correction. A populated pending-receipt custody law
and normal release measurement remain pending. Existing movement laws leave
that new seat empty and do not alone qualify it. External affected logs use
`lexical-map-update-`.

The completed producer uses the original bounded semantic driver rather than
returning after an initial setup service. Both consumers retain its original
step bound and reduction budget. Its populated custody law passes through
a real promotion miss, unchanged boxed point transfer, complete collection
with the actual postcollection hook, and stale-publication recovery without
semantic advancement. The existing overlay-order and flat-promotion/GC
pinned-OTP laws also pass after this shared-driver change. Strict affected
all-target clippy and formatting pass. Normal release measurement remains
pending; these checks establish custody and semantics, not a CPU win.

The shared-driver frozen normal release completes the maintained command
rows with matching answers but no useful gain against the preceding frozen
lookup control. Its Mix campaign fails on the first DREAM rebuild: Elixir's
lexical tracker raises an unexpected case error, followed by a stale
GetMapElements settlement in `beam_ssa_bsm`. No compiler timing is qualified
for this candidate. The preceding qualified performance table remains in
force. The new compiler failure blocks acceptance despite the narrow laws;
trace the lexical producer and dispatch continuation before combining another
change. External command and compiler records use
`lexical-map-update-bounded-`.

The unchanged one-round compiler reproduction fails again. Error-only
qualification diagnostics locate the later fault at opcode nomination:
an original lookup holder still names instruction 541 while execution
reaches another lookup at instruction 517, with no prepared selection.
This excludes candidate comparison or final publication as the immediate
stale-request origin. Identify the control continuation that changes
instruction position while that holder remains live; do not relax its
qualification. The separately committed yielding map-construction correction
is isolated from this reproduction and remains unintegrated.

Source tracing identifies the crossed boundary. Selected map BIF calls share
the completion named Opcode with actual associative/exact bytecode updates.
A tail map BIF arms its original return for the next dispatcher entry. The
lexical completion incorrectly continues the current loop before that return,
allowing unrelated bytecode and a newer lookup holder to execute first.
Qualify the actual activated producer instruction before driving the fitting
update; return BIF requests intact to their original consumer. Independent
source review agrees. Temporary fault diagnostics are removed. The corrected
normal release and dedicated real tail-call law remain pending.

The corrected frozen ordinary release completes all three existing Mix
rounds and their exact artifact/module-set checks. Rebuild samples are
43.000, 42.938 and 42.867 seconds; no-op samples are 4.830, 4.845 and
4.824. OTP medians are 0.357 and 0.227 seconds. These are separate from
the preceding DREAM campaign, not an interleaved adjacent DREAM compiler
comparison. They establish no substantial compiler recovery.

The corrected release also completes the existing paired command campaign
with matching answers. Candidate/control medians in milliseconds are fib
223/220, mutual 148/154, tail 241/242, ring 1000/1009 and gen_server
1262/1259. Fib has paired startup outliers. Mutual ranges from 139 to 154
milliseconds, so its median difference does not establish a useful gain.
No recovery row meets its ceiling, even at the fastest observed samples.
External records use `lexical-map-update-qualified-opcode-`; source and
binary identity remain external with the raw logs.

The corrected opcode candidate's existing ordering and promotion/GC
differential also passes its added real tail put/update case and retained
map alias lookups. The stable-merge construction candidate is now integrated.
Its existing advanced-map differential, extended with reversed separated
duplicates across merge runs and an exact float key, passes against pinned
OTP. The existing full map-semantics differential, affected strict all-target
clippy and formatting pass. Rows and scratch contain only original root
coordinates; the original slab, comparator, deduplication and publication
remain authoritative. Normal release CPU measurement remains pending.

The frozen stable-merge normal release completes all existing Mix artifact
and no-op checks. Rebuild samples are 42.776, 42.833 and 42.821 seconds;
no-op samples are 4.803, 4.812 and 4.807. OTP medians are 0.359 and
0.227 seconds. This establishes no useful improvement against the preceding
42.938/4.830 campaign, and the DREAM campaigns are not interleaved. Removing
the proven quadratic construction topology does not explain the current
compiler gap or qualify a recovery row. Arithmetic and messaging evidence
is reused while iterating; those fixture bodies do not invoke map construction.
Final performance acceptance still requires a coherent current candidate.
External records use `yielding-map-stable-merge-`.

A fresh normal-release compiler diagnostic samples the stable-merge binary
for twenty seconds while the original calendar driver compiles. It records
3974 user-cycle samples with no lost samples and no driver output before
the intentional timeout. This is a leaf-only sample, without call stacks;
it does not qualify elapsed time or identify the parent of a shared helper.
Dispatcher instruction service accounts for 3.33 percent, ArcSwap local
debt access for 2.58 percent, trace-session retirement draining for 2.49
percent and microstate phase transitions for 1.87 percent. Term-source,
publication and map validation costs are spread across separate helpers.
No single named leaf establishes the compiler gap's cause. External records
use `yielding-map-current-compiler-self`.

Source review also establishes a coverage boundary: the selected ABI 2.0
integer body admits at most two Small arguments and X0/X1/Y0 storage.
Fresh runtime admission refuses non-Small inputs. Its instruction validator
excludes tuple projection, map operations and generic term comparison.
Pinned `beam_types:meet/2` operates on union, tuple and map records, so
increasing scalar entry nomination cannot supply its missing generated
execution. The next native boundary needs generated term control sharing
the original interpreter word storage and scoped heap lender, with canonical
map and comparison operations and original suspension continuations.
That requires a governed helper contract beyond the closed integer ABI;
the source limitation alone does not quantify its contribution to the gap.

The subsequent scoped hybrid-child cut reuses one qualified parent descriptor
through semantic child preflight, schedule discovery and checkpoint projection
under the original immutable source borrow. Detached maps still read their
original semantic Store. Only coordinates and version state survive; each
resume qualifies the parent afresh. Independent source review finds no error
precedence or custody change. All seven affected existing hybrid semantic,
alias, cycle, hashing and collection laws pass, as does strict all-target
term clippy. External records use `scoped-hybrid-child-`. This is a qualified
source cut without a measured performance claim; the frozen timing table
remains unchanged until a meaningful integrated execution candidate is ready.

## Scoped term-control release counterfactual

One frozen source produces an ordinary release and a second release with only
`dreamvm-jit-cranelift/scoped-term-control-jit` enabled directly. Neither build
uses diagnostic flags or PGO. CPU 2 and the existing unchanged workloads are
retained. No build runs during measurement. Recorded host samples have at
least 96 percent idle time.

The existing command runner interleaves three rounds across the feature
candidate, same-source default, reconstructed pre-arc DREAM and pinned OTP
29.0.5. Every command finishes successfully; the printed result checks agree.

| Command | Ordinary default ms | Term candidate ms | Pre-arc ms | OTP ms |
| --- | ---: | ---: | ---: | ---: |
| Fib 35 | 223 | 220 | 99 | 139 |
| Mutual recursion | 153 | 154 | 67 | 101 |
| Tail chain | 241 | 247 | 157 | 191 |
| Ring | 1005 | 1007 | 160 | 110 |
| Gen_server | 1271 | 1622 | 204 | 99 |

Fib has startup outliers in both products; the small command differences do
not establish useful gains. Gen_server regresses by 27.62 percent.

Each product separately runs the existing paired Mix sampler for three rounds,
interleaved with pinned OTP and one scheduler. The two DREAM campaigns are
serialized, rather than interleaved with one another. Every rebuild reproduces
the reference artifact set; every no-op compiles no source and preserves its
preceding manifest. They remain fresh-VM measurements, with no boot subtraction.

| Mix command | Ordinary default s | Term candidate s | Adjacent OTP default/candidate s |
| --- | ---: | ---: | ---: |
| App rebuild | 43.246 | 120.848 | 0.358 / 0.355 |
| No-op | 4.807 | 7.609 | 0.227 / 0.227 |

Ordinary rebuild samples are 43.290/43.246/43.098 seconds; term samples are
120.848/120.713/121.026. Ordinary no-op samples are 4.846/4.807/4.802;
term samples are 7.609/7.615/7.597. The large losses are not accompanied by a
comparable OTP change. The term candidate is 2.79 times slower on rebuild and
1.58 times slower on no-op. It does not meet ADR 0009's promotion requirement.
No maintained recovery row meets its historical or OTP ceiling.

### Qualification and restart boundary

The current candidate admits multiple exact term heads within the original
native service, seals its authenticated plan/layout in the retained executable
owner, and rejoins original Task settlement without replaying the escaped
operation. Completed native paid control retires by exact execution owner and
IP; same-site retries retain custody. Existing scheduled native tests and the
real multi-head law pass together, including an actual compound-key Pending
escape. Strict backend all-target clippy, formatting and documentation checks
pass. Existing pinned-OTP equality, tuple and map evidence covers unchanged
semantic consumers. This is affected qualification, not integrated promotion
or final preflight acceptance.

Keep the owning feature default off. The next session starts with attribution
of this exact compiler regression: establish actual generated coverage and the
cost of admission, helper dispatch and native-to-Task escape. Decide whether
that boundary can eliminate repeated work before extending coverage or tuning
small leaves. Do not infer a speedup from the structural source cut or passing
fixtures. Gate, workspace nextest and final preflight remain promotion and
recovery acceptance work.

The ordinary executable SHA-256 is
`3d3b35c4d83c16a28e86f9eeb5e3739f470445b7fb87283e8109100a45707fae`;
the feature executable is
`edb708a2982f0dd261e28439bb7e5e2b6a216d4c940910115ee08fc242070589`.
Frozen executables, source identity, commands, logs and host samples use
`scoped-term-wrap-` under
`/home/devuser/dream-main-disk/tmp/c1-post-closeout-perf/`. Raw evidence remains
outside Git.
