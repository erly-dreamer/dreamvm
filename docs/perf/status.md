# Performance status

This page records maintained performance evidence. Ratios are DREAM divided
by OTP, so lower is better, unless a table labels a throughput ratio as OTP
divided by DREAM.

## Current C1/C3 product

The C1 authority switch and deletion are accepted. Performance recovery remains
open. Compatible bounded integer native execution has a committed ordinary
product default candidate, but its integrated acceptance is pending. Broader
native coverage and useful scheduler scaling remain incomplete.

The latest same-source ordinary release observations are:

| Command | Ordinary default | Recovery ceiling | Remaining ratio |
| --- | ---: | ---: | ---: |
| Fib 35 | 0.223 s | 0.139 s | 1.60 |
| Mutual recursion | 0.153 s | 0.101 s | 1.51 |
| Tail chain | 0.241 s | 0.191 s | 1.26 |
| Ring | 1.005 s | 0.160 s | 6.28 |
| Gen_server | 1.271 s | 0.204 s | 6.23 |
| Mix app rebuild | 43.246 s | 4.539 s | 9.53 |
| Mix no-op | 4.807 s | 1.078 s | 4.46 |

All seven rows use one frozen ordinary release with unchanged workloads.
Command references are measured alongside it; Mix retains the qualified
historical reference, with adjacent pinned-OTP controls. Command time includes
startup. No row meets its recovery ceiling. The
[current runtime evidence](runs/c1-c3-current-runtime-2026-10-09.md) records
variation, product comparisons, correctness and attribution limits.

The direct default-off scoped term-control product has actual scheduled
execution evidence, including compound results and original Pending settlement.
It shares the original heap, roots, generation binding and scheduler owners.
Its same-source release counterfactual regresses gen_server by 27.62 percent,
Mix rebuild from 43.246 to 120.848 seconds, and no-op from 4.807 to 7.609.
Other command differences establish no useful gain. It remains default off.
Current admission attribution identifies costly cold-directory maintenance
before generated execution. Native-region profitability, helper work and
original Task escape still need measured separation. The
[structural performance review](c1-c3-structural-review.md) supplies that
admission evidence, live-source findings and prioritized next decisions.
Structural source convergence and passing fixtures do not qualify performance
or production promotion. The unchanged full binary-parser row remains
unqualified after reaching its correctness deadline. The broader campaign below
adds current ETF/counter evidence and bounded BIF/parser/scaling diagnostics;
the remaining basket still needs current qualification.

## Structural recovery assessment

The [broader runtime measurements](runs/c1-c3-broader-runtime-2026-10-11.md)
extend the current investigation beyond compiler and message work. All plain
answers match pinned OTP. Raw task time is whole-command CPU consumption,
including startup; it is not wall time.

| Subject | Current task time s | Pre-arc task time s | Current / pre-arc |
| --- | ---: | ---: | ---: |
| ETF, full 500 passes | 46.049 | 0.811 | 56.8 |
| Shared counters, full S1 row | 27.479 | 0.723 | 38.0 |
| Identity append, five million iterations, pre-singleton source | 26.292 | 0.029 | about 913 |
| Binary parser, bounded twenty passes | 14.570 | 0.329 | 44.3 |

The identity-append row above predates the accepted singleton `++/2`
correction; its 913x ratio is not a current-tip result. The later
[append measurement](runs/luna-synchronous-append-2026-10-11.md) compares the
frozen ordinary baseline and final source over three direct five-million-call
runs: task clock falls from 26.403 to 9.661 s (63.4%), instructions from
256.522 to 112.975 B (56.0%), and cycles from 134.468 to 48.900 B (63.6%).
This is a local improvement, not qualification of the maintained 200M BIF row.
Measured 2-cell and 32-cell fallbacks use 1.1% and 0.43% more cycles, while
the 31-cell case changes by -0.2%; one paired Mix round shows no application
improvement. The broader performance objective remains open.

### Frozen BIF and subsystem recovery slice

A frozen pre-publication normal-release snapshot includes the singleton append
and selected BIF and scheduler fixes. These whole-command CPU task-clock medians
include startup. The previous product rows are from separate campaigns, so the
local changes are not paired or attributable to one edit.

| Subject | Snapshot s | Previous campaign s | Pre-arc s |
| --- | ---: | ---: | ---: |
| `callext_bif`, five million calls | 7.155 | 9.661 | 0.029 |
| ETF, 500 passes | 21.070 | 46.049 | 0.811 |
| Shared counters, S1 | 20.523 | 27.479 | 0.723 |
| Shared counters, S4 | 25.949 | 35.433 | 0.877 |

All answers match OTP. The five-million-call append diagnostic remains about
247 times its pre-arc row and is not the maintained 200M BIF workload. ETF and
counters also remain far above their pre-arc rows. The S4 counters row uses
about 26% more task time than S1, so it does not show useful counter scaling.
The OTP side of the append hardware-counter comparison has about 51% startup
instructions and does not establish isolated BIF cost. Shared counter updates
still have a large useful-work gap after startup subtraction.

The same snapshot's three-round Mix run produced 43.119 s rebuild and 4.878 s
no-op medians, compared with 43.246 s and 4.807 s. Artifact sets matched, and
each no-op compiled no source files while preserving its manifest. This shows
no Mix gain; both rows remain above their recovery ceilings of 4.539 s and
1.078 s. The CPU rows replay the frozen `perf-counters.sh` and
`perf-subsystems.sh` selections; Mix replays `perf-macro.sh` with three rounds
and one scheduler. Frozen commands, binary and fixture identities, and raw
outputs remain outside Git under
`/home/devuser/dream-main-disk/tmp/c1-c3-recovery-freeze/`. Only executable and
fixture paths were pinned to those preserved inputs. The broader objective
remains open.

### Publication snapshot checks

A separate normal-release snapshot checks the publication changes with the
existing Mix and lookup rows. Three interleaved +S1 Mix rounds measured 42.127
s for rebuild and 4.354 s for no-op, against pinned OTP at 0.358 s and 0.235 s.
The rebuild artifact set exactly matched the OTP reference; no-op compiled no
application source and preserved the preceding manifest. These values are
below the previous campaign's 43.119 s and 4.878 s, but the campaigns are not
paired. They remain about 9.3 times and 4.0 times above the recorded recovery
ceilings of 4.539 s and 1.078 s. The separate boot proxy measured 0.134 s for
DREAM and 0.090 s for OTP; these are different subjects and are not subtracted
from Mix.

The +S1 full `erl halt` counter baseline was 7.050 B DREAM instructions and
3.073 B cycles, versus 0.725 B instructions and 0.367 B cycles for OTP. This
is a whole-command startup baseline, not a boot-to-ready latency. A narrowed
10,000-operation `gen_server` row returned the same result on both VMs. Its
publication snapshot measured 1,054 ms DREAM compute and 10.18 ms OTP compute;
the preceding frozen executable measured 1,038 ms and 11.06 ms in a separate
three-round campaign. The 1.6% DREAM difference does not establish a meaningful
lookup tax, and both snapshots remain over 90 times the adjacent OTP compute.
The historical eleven-round throughput row is a separate boundary and is not
directly compared here. Commands and raw outputs remain outside Git under
`/home/devuser/dream-main-disk/tmp/c1-c3-recovery-freeze/`.

A further integrated release snapshot reuses the same copied Plug+Bandit
fixture and three-round +S1 harness. The ordinary release measured 40.095 s
for rebuild, 4.394 s for no-op and 0.127 s for the boot proxy; pinned OTP
measured 0.350 s, 0.240 s and 0.088 s. Rebuilds compiled both application
modules and matched the oracle artifact set. Every no-op compiled no source
and preserved the immediately preceding manifest. Relative to the separate
publication snapshot, rebuild is directionally 4.8% lower, while the 0.9%
no-op increase shows no gain. These campaigns were not paired. The ordinary
rows remain 8.8 times and 4.1 times above their 4.539 s and 1.078 s recovery
ceilings. Boot proxies are different subjects and are not subtracted from
Mix.

### Second-level publication layout rejection

A later ordinary release combined the semantic cache and BIF identity changes
with a candidate second-level module-entry directory. Its three-round Mix run
measured 39.963 s for rebuild, 4.094 s for no-op and 0.123 s for the boot
proxy. Rebuilds compiled both application modules and matched the reference
artifact set; each no-op compiled no source and preserved its preceding
manifest. The rebuilt app remained above its recovery ceiling, and the boot
proxy remains a different subject from full VM boot.

The standalone 4.094 s no-op did not reproduce in a same-session comparison.
On one prepared app tree, three alternating no-op runs measured 4.415 s for the
prior integrated executable and 4.355 s for the candidate, a 1.4% difference.
All six runs compiled zero source files and preserved the same artifact
manifest. The bounded 10,000-call `gen_server` row returned 10,000 on both VMs;
DREAM compute measured 1,040.36 ms against 10.54 ms for OTP, compared with
1,049.48 ms against 10.40 ms in the prior integrated campaign. This 0.9%
DREAM difference does not establish a useful lookup gain. The macro rebuild
and boot-proxy changes were also small, and the boot proxy samples overlap.

The second-level directory and its candidate-specific laws were removed. The
paired no-op and lookup evidence does not show a useful complete-operation
gain that justifies additional lookup and iteration work. These are integrated
measurements containing multiple semantic and identity changes, so they do not
isolate the layout's causal effect. The earlier shared 64-bucket production
layout remains. Exact release, command, fixture and raw sample evidence stays
outside Git under `/home/devuser/dream-main-disk/tmp/c1-c3-recovery-freeze/`.

### Shared-generation ordinary snapshot

A copied normal-release executable covers the semantic cache, BIF identity
memoization, shared generation views, and the retained 64-bucket module-entry
layout after removal of the second-level candidate. It uses normal release
flags. These integrated samples do not isolate a single change and are not a
paired comparison with the earlier snapshots.

The existing three-round, interleaved Plug+Bandit macro replay measured 40.143
s for rebuild and 4.373 s for no-op. Pinned OTP measured 0.405 s and 0.224 s.
The separate boot proxy measured 0.135 s for DREAM and 0.088 s for OTP; it is
not subtracted from either macro row. Each rebuild compiled the same two
application sources and produced the expected module and artifact set. Each
no-op compiled zero application sources and preserved its preceding manifest.
These are wall-clock medians for the complete macro command, including VM and
Mix startup.

The existing gen_server row returned 10,000 on both VMs. Across three timed
runs after one warm-up, DREAM measured 1,187.59 ms raw and 1,037.89 ms after
subtracting its 149.70 ms startup floor. OTP measured 123.23 ms raw and
10.20 ms of in-process compute. The compute ratio is 101.74x. DREAM compute
uses wall time minus its startup floor; OTP compute uses its in-process timer,
so the raw and compute columns are distinct measurements.

The existing hardware-counter scripts checked each workload answer against
pinned OTP. Their net counts subtract a separately measured boot baseline for
each VM and scheduler count. Rows report instructions and cycles, not elapsed
time.

| Row | DREAM ins / cyc | OTP ins / cyc | Boot share, DREAM / OTP |
| --- | ---: | ---: | ---: |
| `callext_bif`, five million calls | 92.571 B / 35.938 B | 0.706 B / 0.173 B | 1% / 51% |
| ETF round trip, 500 passes, +S1 | 286.300 B / 105.553 B | 2.731 B / 0.475 B | 2% / 21% |
| Shared counters, four workers, three million each, +S1 | 249.697 B / 103.495 B | 2.884 B / 0.905 B | 3% / 20% |
| Shared counters, four workers, three million each, +S4 | 249.821 B / 128.278 B | 2.884 B / 0.833 B | 3% / 20% |

The append row is boot-sensitive on OTP, where startup is 51% of its
instruction total. The ETF and counter rows used unrestricted CPU placement;
they cannot be compared to the earlier CPU-pinned runs. The subsystem
answers were `{85316,2588744882,true}` for ETF and
`{4,3000000,12000000}` for counters. The append answer check also matched.
No elapsed-time or before-and-after performance conclusion follows from these
counter rows.

A separate focused scoped-feature test exercises the same counter loop through
the scheduler's original lender and generated ABI 3.1 entry. The real
`subsys_counters:run(1,7)` fixture returns `{1,7,7}`, commits exactly seven
generated `counters:add/3` calls, and completes a generated backedge. This is
a narrow invocation proof on a test build, not a performance result or an
integrated acceptance gate.

The follow-up `real_scheduler_counter_loop_` filter passes its three real
scheduler laws. They cover zero and unsupported counts with an invalid
reference, preserve the ordinary `Error` and `badarg` result when a positive
count reaches the invalid-reference callback, and verify that a 5,000-update
loop crosses a post-effect yield without replaying an update. A fresh Sol
medium review found no additional risky-join defect. These are correctness
results only; no performance claim follows.

An additional scoped-feature filter passes the cold-refusal directory lookup,
production Executor, and ABI 3.0/3.1 cold-row identity laws. The executor law
waits for natural ABI 3.1 publication, resets its observations, then verifies
that the warm seven-update call commits seven generated effects, returns, and
completes a generated backedge. This run covers the admission lookup. Its
build includes the DirectCountersAdd exception consumer, but these laws do
not exercise that direct exception path. It predates the guarded
direct-exception debit in `dreamvm-interp`; that edit has not been compiled
by this run. The build emitted the existing unused-field
warning for `NativeCounterLoopInvocationScope` and the unused
`ArtifactObjectError::UnsupportedProduct` warning. No direct-helper warning
appeared. These remain focused correctness results, not a performance result.

The ordinary direct `counters:add/3` cut subsequently passes all selected
counter laws. The isolated error law forces a retry after saving its
exception, observes one callback and one BIF debit, and checks the original
CallExt debit exactly once. Its pinned-OTP differential compares class,
reason, and the complete public BIF and fixture frames. OTP's ambient
`erl_eval` callers differ from DREAM's direct fixture entry and are outside
that comparison; full stacks remain available in failure diagnostics.
Fresh Luna review catches the initially missing exception opcode debit;
targeted Sol medium finds no additional custody defect after correction.
The maintained full `counters_add` row was measured on copied ordinary and
scoped release binaries from the same frozen runtime cut, with four workers
and three million updates each. Five repetitions used CPU 2 for +S1 and CPUs
2 through 5 for +S4. Every DREAM and pinned OTP 29.0.5 answer was
`{4,3000000,12000000}`. The script subtracts the same VM and scheduler-count
boot instructions and cycles from each row.

| +S | Ordinary DREAM / OTP ins, cyc | Scoped DREAM / OTP ins, cyc |
| --- | ---: | ---: |
| 1 | 254.008 B / 105.328 B; 2.884 B / 0.933 B | 273.812 B / 103.111 B; 2.884 B / 0.938 B |
| 4 | 254.197 B / 126.356 B; 2.886 B / 0.832 B | 274.206 B / 129.608 B; 2.885 B / 0.809 B |

The ordinary row remains about 88x slower than OTP by instructions at both
scheduler counts, and about 113x / 152x by cycles at +S1 / +S4. The scoped
row is about 95x by instructions and 110x / 160x by cycles.
Boot shares were 3% for DREAM and 20% for OTP by instruction count. A bounded
CPU 2 +S1 replay retained task-clock and confirmed the same answer. Net
task-clock was 20.575 s DREAM and 0.1866 s OTP for ordinary, and 20.129 s
DREAM and 0.1864 s OTP for scoped. The ordinary replay's instruction and
cycle counts matched the script row within 0.1%. At +S4, raw task-clock with
the same-S boot subtracted was 25.048 s DREAM and 0.1691 s OTP for ordinary,
and 25.654 s DREAM and 0.1619 s OTP for scoped.

For task-clock, each cell below gives raw DREAM / OTP CPU seconds, boot CPU
seconds, then net CPU seconds. The ordinary +S1 value comes from the bounded
direct replay; the other values come from the retained script samples.

| +S | Ordinary raw; boot; net | Scoped raw; boot; net |
| --- | ---: | ---: |
| 1 | 21.197 / 0.258; 0.622 / 0.071; 20.575 / 0.1866 | 20.893 / 0.257; 0.763 / 0.071; 20.129 / 0.1864 |
| 4 | 25.725 / 0.261; 0.677 / 0.092; 25.048 / 0.1691 | 26.434 / 0.257; 0.780 / 0.095; 25.654 / 0.1619 |

The bounded +S1 replay also included the available frozen 2f ordinary binary
on the same fixture and CPU. Its net task-clock, instructions and cycles were
20.332 s, 249.655 B and 103.982 B, against 20.575 s, 253.975 B and 105.234 B
for the current ordinary binary. The same replay measured OTP at 0.1866 s,
2.884 B instructions and 0.944 B cycles net. The current ordinary binary is
slightly slower than the 2f reference on this subject. In the separate
fixed-script campaigns, scoped versus same-source ordinary is -2.2% task
clock, -2.0% cycles and +7.8% instructions at +S1, and +2.4% task clock,
+2.6% cycles and +7.9% instructions at +S4. These are not interleaved causal
comparisons.
The full row does not establish that its iterations select the generated
counter entry. The narrow invocation laws prove correctness at their fixture
boundary, not full-workload activation. These rows demonstrate no useful
complete-operation CPU gain, so the ABI 3.1 candidate and ordinary
holderless `DirectCountersAdd` cut are rejected. Binary hashes, exact replay
commands, frozen inputs and raw measurements remain outside Git under
`/home/devuser/dream-main-disk/tmp/c1-c3-recovery-freeze/counters-direct-6a7f256a6-20261011/`.

After deleting both candidates, `cargo xtask gen-fixtures` against pinned OTP
29.0.5 changed only `subsys_counters.beam`,
`selected_counters_magic_ref.beam`, and fixture provenance. Focused checks on
the integrated cleanup passed: native-code lib 78/78, native-statepoint lib
31/31, the scoped JIT refusal/head/generation/Pending filter 5/5, and the
selected counters oracle with `test-observability` 9/9. The oracle includes
all six counters MFAs, pinned error frames, retry, snapshot, GC, and teardown
laws. The builds still report the scheduler's unused `SelectedNativeRunScope`
fields and the JIT's unused `ArtifactObjectError::UnsupportedProduct`; no
deleted counter-scope warning remains.

The ETF phase controls were measured with the frozen shared-generation
executable and pinned OTP 29.0.5 on CPU 2, with three repetitions at `+S1`.
Before timing, the strict one-iteration round trip returned
`{85316,2588744882,true}` on both runtimes. Each 500-iteration phase returned
`{85316,500,true}` on both runtimes. The boot-subtracted instruction and cycle
averages, followed by raw average task-clock per repetition, were:

| Row | DREAM ins / cyc | OTP ins / cyc | Ratio, ins / cyc | Task-clock, DREAM / OTP |
| --- | ---: | ---: | ---: | ---: |
| ETF encode | 40.505 B / 15.725 B | 1.404 B / 0.239 B | 28.84x / 65.69x | 3,703 / 120 ms |
| ETF decode | 57.531 B / 15.314 B | 0.907 B / 0.187 B | 63.42x / 81.76x | 3,685 / 117 ms |

The decoder includes one setup encode. OTP boot share was 34% for encode and
44% for decode, so the counter rows are flagged boot-dominated; task-clock is
raw and does not subtract startup. These phase controls do not replace the
strict round-trip oracle or establish complete ETF performance. Logs, raw
counter files and staged fixtures remain outside Git under
`/home/devuser/dream-main-disk/tmp/c1-c3-recovery-freeze/etf-phase-evidence-20261011/`.

The two phase instruction counts sum to 98.036 B, compared with 286.300 B in
the earlier full ETF row. This is context only: that row used a separate,
unrestricted-CPU campaign, so the totals do not identify the work left outside
the phases or attribute it to copying.

One current-source default-feature frame-pointer build supplies diagnostic
caller attribution for ETF decode and counters addition. The executable was
built from source cut `14dff12f8`; its SHA-256 is
`9c42b36e581be9ec7125c071d324f61daf130936430392585dbbaa0727b57a1d`. Both
captures used `+S 1:1`, CPU 2, and
`perf record -F 999 -e cycles:u --call-graph fp`:

| Workload | Exact result | Samples | Lost |
| --- | --- | ---: | ---: |
| `subsys_etf:decode_only(500)` | `{85316,500,true}` | 3,926 | 0 |
| `subsys_counters:run(4,3000000)` | `{4,3000000,12000000}` | 20,450 | 0 |

These recordings report sampled caller shape, not elapsed time or a qualified
performance comparison. Exact commands, raw recordings, leaf/caller reports,
fixture hashes, and source/build manifest remain outside Git under
`/home/devuser/dream-main-disk/tmp/c1-c3-recovery-freeze/current-14dff12f8-fp-20261011/`.

In ETF decode, root-inventory GC/storage is about 34% inclusive: collection
and compaction frames are nested, so their shares must not be added. GC self
samples are led by `push_b5_trace_work` at 10.81%,
`rewrite_collected_execution_word` at 6.33%, and `direct_object_end` at 4.58%.
The ETF continuation and codec resume are 28.97% inclusive, with recipe plan
resume at 13.83% and `apply_bounded` at 8.20% in that nested path. Decoder
resume is 6.72% inclusive, `DirectRecipeDecoder::resume` is 6.19% inclusive,
and `DirectRecipeDecoder::push_op` is 2.68% self. No separate
`copy_binary_window` symbol was sampled. This current-source capture supersedes
the older 805 capture for GC and construction attribution, because that
capture used stale term-storage code. Neither capture supports a copy
optimization or predicted gain.

In counters addition, `Dispatcher::dispatch_instr` is 58.23% inclusive and
9.90% self. Resolved-MFA dispatch is 25.06% inclusive / 1.77% self; static BIF
dispatch is 13.97% / 3.46%; `BifTable::dispatch` is 16.05% / 0.44%; and the
counters shim is 15.60% / 0.84%. These paths overlap. The argument and term
reference walk is also visible: `BifArgs::with_term_ref` is 11.63% inclusive,
the backend argument path 14.63%, owner term-ref access 18.67% / 5.11%, visitor
projection 10.36%, and tuple-element projection 6.74%. Module export lookup
is 6.38% inclusive / 3.36% self. Atomic `fetch_add` is inlined and has no
separately sampled symbol, so this recording does not isolate its cost. The
dispatch, projection, and export-lookup work remains visible; no next
optimization candidate or gain is selected from this profile.

The bounded B5 trace-queue trial was measured with a normal release built
from source revision `724f4f0c5b30bed767bb9cc7079ddc2c3e6e555c` and the
preserved `2f1f826d7` normal release as the comparison. The baseline and
candidate use the same staged ETF fixture, pinned toolchain, CPU 2, and `+S
1`; each `decode_only(500)` row has three grouped repetitions. At the
pre-trial tip, `execution_word.rs` and the GC heap matched the preserved
baseline sources exactly, while `storage.rs` differed only in formatting. The
candidate changes `execution_word.rs` and `storage.rs`; the full products are
not source-identical, so this remains a bounded integrated comparison rather
than isolated attribution.

| Row | Boot instructions / cycles | Decode instructions / cycles after boot | Raw task-clock per run |
| --- | ---: | ---: | ---: |
| Preserved baseline | 7.064 B / 3.042 B | 57.534 B / 15.266 B | 3,738 ms |
| Queue-skip candidate | 7.062 B / 3.066 B | 56.626 B / 14.849 B | 3,587 ms |

All decode rows returned `{85316,500,true}`. The candidate's boot-subtracted
instruction count was 1.58% lower and cycle count 2.74% lower; raw task-clock,
which includes boot, was 4.05% lower. The candidate also passed the unchanged
full ETF oracle `{85316,2588744882,true}` against pinned OTP 29.0.5. This is
directional evidence from one grouped three-repeat campaign, not an
interleaved or whole-product causal comparison and not a general gain claim.
The integrator retains the bounded queue-skip cut as safe removal of canonical
no-op trace work; it does not establish broader performance recovery.
Focused B5 trace, FIFO failure-order, worklist-bound, collection-closure,
lease, fault, and stopped-collection tests passed. The executable, fixture,
commands, manifests, and raw counters remain outside Git under
`/home/devuser/dream-main-disk/tmp/c1-c3-recovery-freeze/b5-queue-skip-dfb2c4198/`.

The copied binary, fixtures, scripts, toolchain resolution, and raw outputs
remain outside Git under
`/home/devuser/dream-main-disk/tmp/c1-c3-recovery-freeze/shared-generation-2f1f826d7/`.

The first normal-Executor generated-region law returns the expected result but
fails its generated-entry assertion. It therefore does not establish generated
effects or a native backedge; the entry route remains under diagnosis.

The prior integrated scoped-term-control executable measured 77.341 s for
rebuild, 6.010 s for no-op and 0.133 s for boot proxy, against OTP at 0.351 s,
0.238 s and 0.085 s.
Its artifact and no-op checks passed. These sequential campaigns are not
paired, but the feature build is 93% slower on rebuild and 37% slower on no-op
than the ordinary build, which blocks promotion. The narrowed 10,000-call
gen_server row returned 10,000 on both VMs. The ordinary release measured
1,049.48 ms DREAM compute against 10.40 ms OTP, or 100.88x; the scoped build
measured 1,408.87 ms against 11.16 ms, or 126.19x. The ordinary result is
within 0.4% of the prior publication snapshot's DREAM compute in a separate
campaign, so it shows no meaningful lookup change. Neither executable is
close to the OTP reference.

One default-feature frame-pointer diagnostic supplies current caller shape,
not a timing comparison. A higher-resolution recapture of the same copied
binary and fixtures sampled at nominal 999 Hz on CPU 2. Ring returned 50 with
740 samples and gen_server returned 10,000 with 1,384 samples; neither capture
lost samples. In the overlapping ring caller tree, Dispatcher execution was
47.90%, selected send 27.67%, owner-local send admission 27.05%, copy commit
20.33%, prepared graph copy 9.06% and same-owner front publication 7.90%.
Self samples show 0.66% in the prepared graph-copy entry, 0.39% in owner-local
route preparation, 0.31% in copy commit and 0.19% in front publication.
Term-tail preparation and fragment-copy plan preparation each account for
about 0.13% self; root admission accounts for 0.70%. The `ring.erl` fixture
sends its token between local PIDs, so this is the owner-local PID route
through stopped-peer staging, direct copy and front publication. Caller
shares overlap, and the samples do not expose a separate restoration cost.

The gen_server caller tree includes 35.13% in Dispatcher execution, 10.82% in
resolved-MFA dispatch, 5.79% in `try_intercept_send`, 5.26% in selected send,
5.13% in owner-local send admission, 4.59% in copy commit, 3.37% in prepared
graph copy and 0.62% in same-owner front publication. Self samples include
0.48% in resolved-MFA dispatch, 0.73% in fragment-copy plan preparation,
0.54% in detach traversal, 0.36% in multi-fragment copy preparation and
0.15% in the prepared graph-copy entry. Alias reservation, registry lookup
and reply-alias consumption each have about 0.06% self, roughly one sample
apiece, so this profile cannot resolve alias-route cost or distinguish the
request PID send from the alias reply. Pinned OTP 29 `gen_server:call/2` uses
`gen:call/3` with a finite timeout, which creates a monitor alias, sends the
request to the server PID and receives the alias-tagged reply. DREAM resolves
the reply alias through `Destination::LocalAlias`.

The increased sample count does not change the structural decision: the ring
capture points to owner-local send admission, copy commit and publication,
while gen_server shows resolved-MFA dispatch and interception ahead of its
smaller send path. The profile does not show generic recipe staging as a
dominant shared cost, and it supplies no evidence for removing the shared
planner. Tuple field vectors already move into the final canonical recipe;
removing that recipe would require a shared planner refactor. Raw captures
and reports remain outside Git under
`/home/devuser/dream-main-disk/tmp/c1-c3-recovery-freeze/`.

Current evidence supports no bounded messaging deletion. Ring attribution spans
admission, receiver copy and publication, while their self shares are small and
the capture has no separate restoration attribution. Gen_server does not
separate request-PID delivery from alias-reply handling, and its resolved-MFA
self share is small. These captures do not establish that a remaining
lifecycle step is redundant.

The owner-local arrival inline-state trial was rejected. Seven interleaved
normal-release ring runs returned the fixture's exact result, `50`, for both
the trial and the retained queue-skip baseline. Median time moved from 608 ms
to 604 ms, but the candidate spread was 37 ms versus 8 ms for the baseline.
This is not a useful repeatable whole-row gain. The trial was deleted; the
resident `Process` layout and prior arrival representation remain unchanged.

ETF and counters have material useful-work gaps after same-subject boot
subtraction. Smaller append/parser diagnostics retain boot qualifications;
they do not qualify their larger authored rows. Full `erl halt` startup uses
about 6.9 times the historical instructions and is a separate subject from
direct-MFA admission.

Current same-source frame-pointer callers strengthen the structural diagnosis:
map-free ETF's compound comparison is 28.63 percent inclusive, codec 8.99
percent and GC 2.02 percent in distinct branches. Identity append returns its
original root without copying the list but still installs general yielding
state and leaves/re-enters its loan for source retirement. Counters finish in
the same loan, yet argument/handle qualification and generic call settlement
are material; atomic-update code is not the leading visible cost. Historical
native counter/append loop coverage is separately source-proven lost.

One full ETF frame-pointer capture on the existing `14dff12f8` diagnostic
binary returned the exact `{85316,2588744882,true}` result. It sampled the
existing ETF workload at CPU 2 and `+S 1:1`, at nominal 99 Hz. It shows material
map-update semantic work: `start_or_resume_lexical_semantic_sources_inner`
has 8.93 percent self and 19.65 percent inclusive samples;
`preflight_rooted_pair_child_in_source` has 5.26 percent self and 9.61 percent
inclusive. Resident-root fulfillment is 5.50 percent inclusive, with
`fulfill_map_update_resident_semantic_root_with_identity` at 4.40 percent.
These inclusive paths overlap and must not be added together. The code keeps
its source and wire workspace through the internal loop; source reopening
occurs when the semantic pair asks for another resident root. This sampled
profile does not establish how often that boundary occurs, and it is not a
timed performance result. The older storage-heavy decode attribution predates
the current-source decoder capture recorded above and does not qualify
current GC or construction attribution. Raw
data and reports remain external under
`/home/devuser/dream-main-disk/tmp/c1-c3-recovery-freeze/`.

### Lazy term full-plan comparison

Three-round `perf-macro.sh` runs compared the retained ordinary CallExt binary
with a normal-release candidate containing the lazy full-plan term-storage
change. The production source delta was confined to term storage; the
interpreter delta added test coverage. Both runs used CPU 2, one scheduler, and
the pinned OTP 29.0.5 oracle. Rebuild medians were 40.127 s and 40.109 s;
no-op medians were 4.168 s and 4.152 s. Their DREAM sample ranges overlap:
40.087 to 40.139 s versus 40.109 to 40.155 s for rebuild, and 4.166 to
4.170 s versus 4.146 to 4.167 s for no-op. These wall-clock samples show no
measurable Mix improvement. Each run compiled the same two application
sources, passed the expected module and artifact-set checks, and verified that
each no-op compiled zero sources and preserved its preceding manifest. The
script checks the artifact set, not byte identity of DREAM and OTP BEAM files.
The boot proxy compares different subjects and is not subtracted. Executables
and complete raw logs are retained outside Git under
`/home/devuser/dream-main-disk/tmp/c1-c3-recovery-freeze/lazyterm-37436fcf/`.

### Paired resident-root admission

The paired semantic-root path was measured with the ordinary release built at
source revision `0e787ff12`, compared with the retained queue-skip release at
`724f4f0c5`. The later `5962ccb6b` test-only correction changes no release
code. Both binaries used the unchanged ETF fixture, pinned OTP 29.0.5, CPU 2,
`+S 1`, and three interleaved `etf_roundtrip` runs at 500 passes. Every run
passed the pinned OTP equality check for `{85316,2588744882,true}`. The
paired-root candidate preserves the original term owner and resolves both
resident roots before publishing either slot.

| Pair | Queue-skip ins / cyc | Paired-root ins / cyc | Queue-skip task-clock:u s | Paired-root task-clock:u s |
| --- | ---: | ---: | ---: | ---: |
| 1 | 285.756 B / 104.535 B | 272.970 B / 99.012 B | 20.510 | 19.385 |
| 2 | 285.747 B / 105.226 B | 272.957 B / 98.818 B | 20.688 | 19.357 |
| 3 | 285.723 B / 105.415 B | 272.951 B / 99.058 B | 20.650 | 19.401 |
| Median | 285.747 B / 105.226 B | 272.957 B / 99.012 B | 20.650 | 19.385 |

Instructions and cycles are boot-subtracted by the existing script. The
reported `task-clock:u` values are CPU time, not elapsed wall time; the table
subtracts each run's DREAM `+S 1` boot task-clock from its full-row task-clock.
The median full-row CPU reduction is 6.13%, with lower candidate task-clock in
all three pairs. This is a bounded local gain, not recovery to OTP or the
historical product ceiling; the broader ETF gap and remaining maintained rows
are still open. The three single-run pairs are a small sample, and task-clock
subtraction retains boot-control variability. Binary manifests and raw
captures remain external under
`/home/devuser/dream-main-disk/tmp/c1-c3-recovery-freeze/yielding-semantic-pair-0e787ff12/`.

Earlier Mix callers identify compound semantics, writable construction and
file-return/import publication. Historical no-op and full-boot profiles
expose full-collection successor copying; current publication shares unchanged
buckets, so that mechanism is addressed without an isolated measured gain.
The remaining Mix gap is unresolved. These are workload-specific findings,
not additive percentages or predicted savings.
The structural review now prioritizes complete ordinary-operation contracts,
then result/code publication and useful generated regions. The inactive term
experiment's admission cost remains a promotion blocker.

A fixed-work real-BEAM numeric control shows a useful positive result: current
worker spans improve over the predecessor at both scheduler counts and scale
2.59 times from S1 to S4, against 1.58 times historically and 3.93 times on OTP.
Actual generated execution appears on four scheduler threads across four
physical cores. Whole-command latency still regresses; startup and other
command overhead remain separate. This control does not establish
message/application scaling or product acceptance.

The performance objective is not established by the authority cut. The current
evidence separates necessary ownership costs from implementation choices that
can erase the expected benefit of compact storage:

| Boundary | Required contract | Design choice under examination |
| --- | --- | --- |
| Ordinary construction | Exact destination accounting, aliases and moving roots when growth relocates storage | Unsupported fitting recipes still replace and rewrite the existing heap |
| Message operation | Receiver-owned graph, ordered publication and fresh lifecycle admission | Successful local work passes through general request/result custody and repeated context transitions |
| Native quantum | Exact reduction debit, interrupt observation and publication at suspension | Retained execution repeatedly reconstructs and qualifies general backend and scheduler state |

The integrated Float, non-tail PID send/3 and canonical trace-phase candidate
reduces Mix rebuild time by 30.94 percent against the preceding normal release
campaign, while no-op changes by less than one percent. Gen_server improves
by 4.13 percent against its adjacent control; ring and the native command rows
establish no meaningful gain. These combined observations do not isolate any
one component. All existing answer, artifact-set and no-op preservation checks
pass, and no recovery row meets its ceiling.

These are structural questions about complete operations. Removing one
unsupported writer or cold lock can test part of the explanation, but does not
vindicate the remaining design. The Float correction has affected ownership
and pinned-OTP numeric evidence; the combined application result supports
ordinary construction as substantial work without assigning the gain solely
to Float. The retained native tail already executes its full zero-parent
region, so missing broader JIT coverage does not explain that row's residual.
Broader coverage remains necessary for other workloads.

Ordinary generic opcode BIF invocation and fitting settlement already run
under the same original term borrower. The canonical callback executes once;
only declined or escaping outcomes reach scheduler settlement. Pre-callback
cohort admission preserves argument roots and resource, exception and async
escape custody. Reusing empty retired storage can reduce allocation without
inventing another callback path. Removing request matching or same-IP replay
alone does not establish removal of a heap lease boundary. Similarly, ordinary
Small, Nil and class readers already avoid full cold-directory construction;
that remembered cost is not a current explanation for the application gap.

Earlier caller attribution identifies fused imported-term results from ETS,
persistent-term lookup and file returns. The integrated fitting tuple/cons
result cut avoids whole-owner replacement for supported imported graphs.
Snapshot assembly and unsupported generated families retain replacement.
That earlier profile does not establish current caller shares.
Complete relocation requires whole roots once selected, but the result
lifetime alone does not require selecting relocation. Fitting term builds,
including Float, and eligible Fragment imports append without tracing the
entire retained graph. Import preparation still validates source graphs and
retained root coordinates, scans vacant destination capacity, and stages
publication metadata. Unsupported output shapes and capacity misses select
replacement, whose candidate validation initializes heap-sized marks and
traces combined retained and exported graphs. Some replacement imports also
scan selected source roots for binary accounting. Compiler attribution must
distinguish these paths before assigning retained-graph work to fitting
imports generally. Similarly, messaging needs
attribution through the complete successful hop, and native execution needs
its remaining slot/control costs separated
from frame publication. If the required copying and lifetime costs dominate
after repeated protocol work is removed, the selected model needs
reconsideration under its existing safety and BEAM contracts.

The complete borrowed Dispatcher PID-send consumer improves the existing ring
command from 1.664 to 1.260 seconds against its adjacent frozen control, or
24.28 percent. The affected real-BEAM send, root, GC and retry checks and strict
owning-library lints pass. Gen_server establishes no gain and rises from 1.347
to 1.366 seconds; its maintained request and alias reply do not qualify for this
opcode-only consumer. The improvement supports execution continuity as one
substantial cost, but ring remains 7.88 times its recovery ceiling. It neither
explains the application gap nor settles the required copying model.

The next implementation choice depends on three unresolved design questions,
in priority order:

1. Are ordinary compact-term reads cheap through the actual consumer APIs?
   Matching and guards can prepare source roles, barriers and semantic state
   around an otherwise synchronous read. A corrected-product Mix caller
   profile must separate this preparation from genuine semantic traversal.
   If preparation has little self cost, read-boundary redesign is not the
   explanation for the application gap.
2. Does compact construction amortize preparation across useful work?
   Inline cons and tuple construction remove dispatch reconstruction, but
   generic writers still prepare staging buffers and recipes. Parser and Mix
   attribution must distinguish this preparation from necessary destination
   writes, collection and allocation accounting before another writer change.
3. Is receiver copying plus ordered publication competitive with the prior
   sharing model? The complete borrowed PID send retains copy planning,
   terminal preadmission and the original Action. Its measured result must
   establish whether preserving dispatch continuity removes substantial work.
   A small result requires reconsidering the copying and publication boundary,
   rather than assuming that extending more borrowed lanes will close the gap.

Useful generated coverage is a separate cross-cutting constraint. The current
Small-only scalar product cannot restore historical parser and Mix heap/BIF
coverage merely by being enabled. Complete execution regions must preserve
their original lexical lenders across supported operations. Fib and tail
already execute fused regions; broader admission cannot explain their residual
body or yield-publication costs. Exact lifetime, interrupt and root obligations
remain required, while the narrow scalar ABI and admission scope are design
choices. Neither useful coverage nor the selected term-access design is
accepted as performant by the authority closeout.

The corrected runtime-owner diagnostic now supplies real Mix caller evidence.
Heap-word rewriting has 26.97 percent self samples in rebuild and 19.56 percent
in no-op. Rebuild callers lead chiefly through relocated-space initialization
and stateless BIF result construction; no-op callers include persistent-term
import. The generic result builder prepares a replacement and rewrites existing
young and old contents even when its descriptor keeps the existing capacities.
Both the profiled source and current source already attempt nonmoving append
before this fallback. The missing explanation is why real application results
miss that admission, rather than an absent append-first branch. Retained word
capacity alone does not prove that typed-record bytes, node shapes or writable
alias rules permit a nonmoving commit.
This makes whole-heap reconstruction during ordinary construction a stronger
current investigation than extending another send lane. It does not prove that
every observed replacement fits an available nonmoving writer, or predict the
gain from changing it. The next source review must establish those exact
admission and refusal boundaries. These are diagnostic samples of the corrected
preceding product, not current-tip timing acceptance.

One concrete admission gap is `TupleUpdate`, the sealed result recipe produced
by `erlang:setelement/3`. The fitting single-tuple writer accepts only fresh
`Tuple`, and the generic term-tail writer excludes tuple updates. This forces
replacement even when the new tuple's words fit. A complete fitting update
would resolve original and changed fields under one source loan and append a
fresh tuple through the existing canonical commit, preserving aliases and the
unchanged moving fallback. The current profile does not identify how much of
its replacement cost comes from this recipe; that observation precedes
implementation selection.

The bounded Mix replacement diagnostic rejects tuple updates as this rebuild's
next explanation: its latest snapshot contains none. At the 8,192-replacement
snapshot, 7,718 builds are physically fitting but unsupported, and 7,013 contain
Float recipes. Every replacement added between the 4,096 and 8,192 snapshots
contains Float. Unsupported fitting replacements account for about 744 million
existing prefix words, compared with about 1.54 million at word/slot misses.
These are observed source extents, not CPU costs or final run totals. The
current term-tail writer excludes Float despite the existing canonical typed
float descriptor. The selected next cut admits those results through that
original writer, retaining nonfinite rejection, slot/byte limits, accounting
and complete-root moving fallback. No-op has few Float recipes and still
needs separate attribution of its unsupported fitting imports and builds.
The diagnostic is deleted after the unchanged Mix correctness checks pass;
raw bounded observations remain external.

The current ring evidence challenges the uniform request/result protocol on
ordinary operations. Disassembly proves kilobyte-sized control-carrier moves
around a message containing only three heap words. Keeping the RunLease alive
is insufficient if dispatch, settlement and completion still reconstruct and
move general-purpose custody between them. The next architectural question is
whether the original dispatcher, heap lender and resident custody can cover
the complete common send/receive operation, with exceptional custody prepared
only at actual refusal, effects or suspension. Receiver copying and fresh
publication fences remain required.

Earlier publication of an exact copied FIFO front tests one part of that
composition. It retains the original Action, so it cannot establish removal
of the whole completion path or answer the larger design question. A complete
operation correction should remove the identified carrier moves and redundant
completion work in the existing profile. If the large gap remains, the heap
copy and lifetime model still needs reconsideration; small improvements do not
settle that choice. Current attribution does not establish that required
graph copying explains the dominant regression.

The accepted authority cut proves ownership and deletion, not that the new
operation paths require less CPU work. Recent small improvements do not close
the much larger messaging and application gaps. Further recovery work must
distinguish three causes: costs required by the selected representation,
repeated work introduced by its implementation, and lost execution coverage.

The structural reassessment finds that several consumer interfaces discard
facts held by their enclosing owner and rebuild general-purpose state for a
local operation. One authority is therefore necessary but insufficient: the
ordinary instruction, message claim and generated region must also preserve
their original loans through the complete operation. Ownership transfer,
portable materialization and moving-root preparation belong at actual
suspension, movement or growth boundaries. Fresh process-death, route,
publication and failure checks still belong at their real commit boundaries.

This diagnosis does not explain the whole regression. Ring still needs about
a ninety-percent time reduction to reach its qualified pre-arc reference.
The exercised diagnostic attributes 16.58 percent of self samples to PID
projection and terminal reads, and 8.34 percent of inclusive samples to graph
preparation. Even treating both as removable and disjoint cannot account for
that recovery. These are older diagnostic executable observations, not a
cost partition of the latest release. Small boundary wins do not exonerate
the remaining term, semantic-materialization and execution design. If the
required copying and lifetime model dominate after incidental reconstruction
is removed, that model needs reconsideration within the sole-authority and
BEAM contracts.

General semantic operations show the same interface pattern. A compound
comparison enters instruction-barrier and capacity checks, retains operand
root roles, joins the lease, executes bounded traversal and clears the
continuation state. The pre-arc path compares its existing owned operands
directly. Retained roots and continuation custody are necessary when work
suspends; a synchronous comparison on original borrowed sources need not
begin by constructing a suspended operation. This is a candidate design
distinction, not an attributed dominant cost: workspace buffers are reused,
the workspace lending callback only splits fields, and its inclusive profile
share contains dispatch and semantic descendants. Those parent percentages
must not be added or described as workspace allocation overhead. Current
immediate shortcuts and targeted source validation also remain in place.

The reconstructed pre-arc ring and gen_server controls change little with JIT
disabled. Their regression cannot be explained by JIT restoration alone.
Ordinary current BEAM sends detach into `ResidentOwnedSendPayload`, construct
an Owned staged message, and install it through the Owned inbox lane. That lane
already attempts nonmoving installation before complete receiver inventory.
Nonmoving installation still prepares and copies the message into the receiver;
it avoids relocation, not all copying. The separate ExactCurrent lane requests
inventory first, but its public detachment constructors have no current runtime
callers. Optimizing that lane cannot establish ordinary messaging recovery.

The old refcounted term representation and current detached graph publication
have different lifetime and copying costs. ADR 0049 explicitly selects copying
detached compounds into the receiver heap for Slice 5b. Its separate Slice 5c
requires attachment-aware tracing, quiescence, exit cleanup, retirement, reuse
and density proof before opening general zero-copy attachment. Existing shared
binary or native backing does not establish that boundary for tuple and cons
graphs. This is a selected design cost, not merely unfinished scaffolding.
Eliminating intermediate plans and
unnecessary receiver scans is implementation work. Eliminating the graph copy
itself needs a qualified ownership and lifetime boundary; it cannot be claimed
as a consequence of using one heap authority. Current evidence does not yet
separate these costs sufficiently to conclude that the representation meets
the performance objective.

Native recovery has a distinct coverage problem. The selected default candidate
executes bounded integer recursion. The earlier scalar-leaf extension nominates a
callee only after the ordinary interpreter external-call transition, leaving
the external caller interpreted. It does not restore the previous generated
external caller or heap-BIF coverage. A fast scalar body can still pay repeated
interpreter, holder and native entry costs at each boundary. Coverage recovery
must therefore address complete execution regions and their original root,
debit, exception and return boundaries, rather than assume leaf nomination
restores a workload.

The integer product also builds only the first admissible head of a source;
other entries are usable only when present in that artifact's definition
group. This is a product-selection restriction, not a canonical-root
requirement. Recovery needs complete useful generated regions and multiple
qualified heads where workload attribution establishes their value. Fused
integer workloads already execute natively, so broader admission alone
cannot explain their residual body and publication costs.

The current external-caller candidate retains generated control across real
canonical external dispatch and normal Return. Its real incoming-call,
overflow, throwing-generation, trace-interrupt, yield and purge checks pass.
This restores bounded acyclic caller coverage; it does not establish coverage
for the maintained recursive external-call workload or a measured CPU win.

The next design decisions require complete live producer-to-consumer traces
for these large gaps, matched against the existing caller profiles and frozen
comparators. A candidate needs a current consumer and a reason its removed
work is substantial. Required safety checks remain; repeated reconstruction
and cold fallback admission on a qualified fitting operation are candidates
for removal. If the representation itself requires the dominant cost, the
design must be corrected within the sole-authority contract. The current
structural acceptance does not waive that performance requirement.

The current direct-send consumer provides a complete lexical scope: the
sender heap and distinct stopped receiver remain borrowed through Inbox
preadmission, staging, guarded installation and arrival publication. Its
direct-copy adapter nevertheless turns the qualified traversal into generic
values, nodes, per-node field buffers and placements before preparing the
canonical tail stage. Removing Fragment production therefore does not remove
all intermediate graph reconstruction. The fitting Owned import likewise
avoids complete receiver inventory; only its capacity miss admits moving roots.
Attributing every small send to a whole-receiver scan would be incorrect.

The architectural direction is to make that complete operation, or a complete
generated execution region, the hot boundary. Preserve its original source
loan and scalar facts, and prepare transfer or moving-root machinery when an
actual growth, suspension or movement boundary requires it. For direct copy,
preparing the canonical tail stage from the qualified traversal can remove
intermediate materialization while preserving alias mapping, descriptor
custody and every check before writes. Source establishes the repeated work;
current measurements do not establish its share of the messaging gap. This
direction needs attribution before another implementation cut. If mandatory
receiver graph copying dominates after those costs are separated, its selected
ownership design must be reconsidered through the existing attachment boundary.

One concrete arithmetic mismatch sits above the physical heap. The lower
numeric projection preserves `RegionSetNumber::Small`, but
`dreamvm-bif-traits::TermRef::as_number` converts it to an owned `BigInt`.
The shared selected binary arithmetic body then computes in that vocabulary
and prepares a generic destination build even for a fitting small result.
Inline settlement can remove a scheduler round trip while retaining these
conversions and plans. This cost is introduced by the facade and consumer,
not required by the tagged word or receiver heap ownership. Its CPU share
still needs qualification before attributing the wider application gap to it.

The current arithmetic correction keeps fitting checked small addition,
subtraction and multiplication in the original immediate terminal. Overflow
and other number classes retain the existing projection and result-build path.
Its boundary checks establish the removed conversions and plans, but workload
measurements must establish their effect on the remaining gaps.

The bounded direct-copy candidate instead changes a selected messaging cost:
same-owner delivery copies the original lexical graph directly into the
receiver tail, retaining ordered arrival admission and receiver-owned roots.
It removes immutable Fragment production and receiver Fragment rediscovery;
it still traverses the source, plans destination records and performs a heap
copy. Small ring messages contain only three heap words, so eliminating that
copying stage cannot be assumed to recover the full messaging gap. A fresh
caller profile must distinguish remaining admission and root work from actual
graph work. Neither this boundary nor broader native caller coverage is
accepted on source structure alone.

The complete direct-copy route now uses one stopped-peer loan for original
Inbox preadmission, graph staging, guarded commit and miss cancellation. Wake
qualification follows restoration. It removes a duplicate withdrawal and
restoration introduced by the first implementation, while retaining the exact
seat, root, arrival and containment contracts. The real send, receive,
mailbox-cap and collection checks pass. The combined corrected candidate establishes no additional messaging win;
its measurement does not isolate the direct-copy contribution.

A frame-pointer diagnostic now recovers runtime caller chains. Ring spends
11.76 percent of sampled cycles under source detachment; gen_server spends
6.49 percent there. Source review finds that the producer's direct-copy gate
requires no sequential trace destination, although every ordinary local PID
has that destination. Destination description is not token activity. The
correction admits tokenless sends using the original current-token predicate;
active tokens retain canonical propagation, and direct tokenless Inbox
delivery retains Reset. The pinned-OTP reset differential, scheduler trace
oracle and affected real-BEAM delivery, receive, mailbox and root checks pass.
Normal-release ring and gen_server medians increase by 4.97 and 4.27 percent
against the adjacent identity-source control. Fib and the one-pass parser
establish no gain. The corrected eligibility predicate earns no performance
claim, and no recovery row qualifies.

This result requires reassessing the complete operation rather than another
small adapter improvement. Removing a branch sampled at 11.76 percent of ring
cycles could not alone close the roughly thirteenfold command-time gap even
if its replacement were free. The diagnostic samples and command times have
different executable classes, so this is a scale comparison, not a precise
speedup prediction. The current fitting path still prepares generic copy and
build plans; physical graph copying, source qualification and publication
remain distinct costs. The next attribution must establish which work dominates
after the now-reachable direct path. If generic reconstruction dominates,
revise the consumer around one complete lexical operation. If mandatory graph
copying dominates, reconsider the selected attachment and lifetime boundary.
Neither conclusion follows from authority deletion or a passing oracle alone.

The corrected-gate caller profile still observes source detachment and Owned
inbox installation, with no direct graph-copy caller. Live source explains
that result: the direct consumer recognizes only `Routed(Local)` destinations,
whereas the ordinary single-owner composition prepares `OwnerLocal` when PID
routes are disabled. These command rows therefore do not measure completed
direct copy. The next ordinary send boundary must consume the existing
OwnerLocal authority; enabling a different routing composition to exercise a
consumer would not recover the measured product.

The ordinary OwnerLocal consumer now uses the original arrival transaction,
rooted Inbox row and one stopped-peer heap loan. Matched normal-release ring
medians decrease from 2.071 to 1.637 seconds (20.96 percent), and gen_server
from 1.388 to 1.326 seconds (4.47 percent). All answers match, and affected
real-BEAM delivery, receive, capacity and root laws pass. Fib and one-pass
parser establish no material gain. This is a completed boundary with a
measured benefit, but messaging remains far above its recovery ceilings.

The quiet binary escript supplies another structural failure. A diagnostic
caller profile attributes 60.70 percent of sampled cycles to repeated native
product preparation. A separate diagnostic observes repeated preparation of
OTP `beam_types`, each ending at an unsupported initialization. The provider
maps that immutable refusal to a retryable lowering failure, so hot calls
repeat whole-source analysis instead of advancing the canonical scanner.
The correction distinguishes unsupported admission from allocation and
inconsistent semantic failures, and reuses a complete no-definitions result
across heads of the exact weak callable generation. Neither diagnostic is a
qualified timing result. The unchanged binary differential now passes in
26.433 seconds under its original 60-second limit; the integrated send reset
differential and affected source-generation refusal laws also pass. Other
broad-sweep failures still need their own affected observations.

The exercised ordinary send profile observes direct graph-copy preparation
at 8.34 percent of sampled cycles. PID projection and its terminal-liveness
reads instead account for 16.58 percent of distinct self samples across seat
validation, Action admission, peer withdrawal and system-drain adapters. A
complete Store discovery and claim boundary is a stronger next candidate than
another copy-plan adapter edit. It must preserve fresh qualification at actual
claims and publication; global check deletion or a second identity authority
would be unsound. The later native-refusal repair establishes no further gain
in the matched messaging, fib or one-pass parser commands. Its normal-release
exact binary battery completes with OTP-equivalent probes under the unchanged
limit.

Construction has a related operation-boundary mismatch. Fitting cons and
tuple dispatch formerly returned typed requests to owning settlement inside
the same active kernel and heap scope. This was dispatch exit and re-entry,
not a runqueue round trip. The current candidate forwards the original
current heap lender into the canonical nonmoving writers, sharing the
original preparation and publication rules with stopped fallback. Success
retains its already paid opcode debit; preparation refusal restores the exact
original unpaid budget. Moving misses, suspension and effects retain the
canonical owning boundary. Affected compilation, strict library clippy and
real-BEAM construction, collection and delivery checks pass. Matched normal-release medians improve gen_server by 2.99 percent and
the one-pass parser by 1.04 percent against the adjacent control. Ring and
fib samples overlap; no recovery row reaches its ceiling. This boundary
removes repeated settlement but does not establish the required larger gain.

The identity lifetime audit identifies a stronger discarded premise. The
Scheduler retains its original VM identity runtime owner throughout execution;
only final owner-group retirement can terminalize identity. Generic PID APIs
receive a domain observer and repeat terminal-liveness reads because that
observer alone can outlive runtime ownership. A scoped borrow of the existing
runtime owner can qualify same-VM identity without those reads. A generic
RunLease or heap scope is not sufficient proof, and directory movement, death
and term-admission checks remain independent. This is a candidate API
boundary correction, not evidence that all hot checks can disappear.

The complete runtime-owner borrow passes affected identity, BEAM delivery,
collection, root and Action retry checks. Matched normal-release gen_server
medians improve from 1.308 to 1.274 seconds, or 2.60 percent. Ring and fib
samples overlap their preceding controls; the one-pass parser establishes
no improvement. No recovery row reaches its ceiling. The small outcome means
the preserved lifetime premise is useful but insufficient; subsequent work
must attribute the remaining complete-operation costs rather than infer a
large gain from the removed checks.

The current longer ring diagnostic confirms that most work remains outside
bytecode dispatch. Dispatcher execution has 17.30 percent inclusive samples;
send settlement has 17.78 percent, and system completion has 18.34 percent,
including staged wakeup drain. These are nested scopes, not additive costs.
Canonical direct graph preparation has 8.14 percent. The emitted diagnostic
also moves large send and driver-result packets, distinct from the message
graph. This supports revisiting complete producer-consumer boundaries rather
than attributing the whole gap to compact storage or graph copying.

The selected next candidate consumes a fitting same-owner arrival through
the existing canonical mailbox-front transaction while the original receiver
remains borrowed. The producer already installs the rooted row; the later
drain rediscovers that same receiver and opens another execution context.
Fusion must release arrival admission before consuming the exact new FIFO
front, retain credit, receiver trace, scan and signal rules, and settle the
original Action and wake disposition after restoration. An accepted arrival
that cannot complete remains in its original row for the ordinary consumer;
it never becomes another sender attempt. This candidate has no measured win.

Binary matching still reconstructs destination lists, old register arguments
and an output cohort through owning settlement. Its immutable cursor and alias
semantics need explicit consideration before replacing that transaction.
Native coverage and these interpreter boundaries are separate recovery
questions.

A further concrete projection mismatch is the identity adapter's source
reconstruction. The original owner lender already supplies a qualified,
immutable B5 view. PID and reference callbacks reopen the complete cold
descriptor directory, allocate its record plan, and repeat projection through
standalone helpers. Work for one field therefore grows with unrelated live
descriptors. The reviewed correction reuses the original lexical view and
checked selected descriptor, while retaining standalone refusal order and
the original identity lifecycle consumers. This is an implementation cost,
not required by receiver-owned graph copying. Existing affected identity,
relocation, resource and publication laws pass. The affected measurements are
complete. Matched quiet-host samples overlap for ring and gen_server; parser
and fib establish no gain. No recovery row qualifies.

The maintained mutual-recursion and tail-chain fixtures already execute
complete fused native regions. Retained resume performs no compilation.
Their execution gaps cannot be attributed to cold compiler admission alone.
Existing mutual CPU counters use argument 40, while the short wall row uses
32; their ratios must not be transferred between inputs. A same-child native
tail diagnostic now attributes 28.77 percent of sampled user-cycle periods to
the captured generated body, 0.51 percent to its adapter/remainder and 70.72
percent outside that selected executable mapping. ArcSwap access and trace
lifecycle query are prominent distinct self leaves. This zero-parent workload
supports investigating scheduler and resume work before body tuning; it does
not attribute the whole outside share to parent reconstruction or one bridge.
Sampling begins at first native entry and is diagnostic, not qualified timing.

## Historical baseline

The following complete baseline compares the release defaults at capture with
OTP 29.0.1 at matched scheduler settings. It predates the C1 heap and root
cutover and its disabled legacy generated execution. Its tables characterize
the historical product, not the current runtime composition.

The latest complete baseline is
[v0.8-full-baseline-2026-08-02.md](runs/v0.8-full-baseline-2026-08-02.md).
It refreshes CPU, subsystem, daemon, wall-clock, hot-BIF, application,
scheduler-saturation, distribution, memory, startup, native-boundary, and
application-compiler measurements. Every maintained measurement completed;
the dated record includes the setup failures repaired before rerunning them.
The preceding CPU-focused baseline is
[v0.8-pre-aot-baseline-2026-08-01.md](runs/v0.8-pre-aot-baseline-2026-08-01.md).
The binary-match ownership follow-up and refreshed subsystem rows are in
[bitmatch-ownership-repair-2026-08-02.md](runs/bitmatch-ownership-repair-2026-08-02.md).
The rejected shared-command follow-up is in
[bitmatch-shared-command-rejection-2026-08-02.md](runs/bitmatch-shared-command-rejection-2026-08-02.md).
The retained startup and multi-VM AOT matrix is in
[aot-multivm-startup-2026-08-02.md](runs/aot-multivm-startup-2026-08-02.md).
The bounded native-cost observation is in
[native-cost-encode-hex-2026-08-02.md](runs/native-cost-encode-hex-2026-08-02.md).
The second bounded observation is in
[native-cost-term-to-binary-2026-08-02.md](runs/native-cost-term-to-binary-2026-08-02.md).
The retained shared AOT/JIT counter lowering and refreshed counter baseline are
in
[counters-native-boundary-2026-08-02.md](runs/counters-native-boundary-2026-08-02.md).

## CPU instruction baseline

These quiet-host rows come from `scripts/perf-counters.sh` with boot cost
removed and seven repetitions. The default release build enables the JIT and
jemalloc.

| Workload | DREAM instructions | OTP instructions | Instruction ratio | DREAM cycles | OTP cycles | Cycle ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| fib | 3.531 B | 2.841 B | 1.24 | 0.610 B | 0.662 B | 0.92 |
| mutual recursion | 15.693 B | 12.014 B | 1.31 | 2.882 B | 2.646 B | 1.09 |
| tail-call chain | 2.119 B | 2.944 B | 0.72 | 0.520 B | 0.539 B | 0.97 |
| ring | 10.729 B | 2.109 B | 5.09 | 4.266 B | 0.847 B | 5.04 |
| gen_server | 41.192 B | 3.251 B | 12.67 | 14.692 B | 1.247 B | 11.78 |

Native recursion remains near cycle parity with OTP. Ring and gen_server are
still dominated by process and term machinery, and their instruction ratios
have risen from the July 17 v0.8 checks of 4.39 and 11.81.

### External-call paths

The focused counter rows use larger workloads so VM boot is at most 10% of the
raw measurement.

| Workload | DREAM instructions | OTP instructions | Instruction ratio | DREAM cycles | OTP cycles | Cycle ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| call_ext | 16.980 B | 6.525 B | 2.60 | 2.183 B | 2.842 B | 0.77 |
| call_ext BIF | 19.419 B | 28.352 B | 0.68 | 2.575 B | 6.561 B | 0.39 |

The `erlang:++/2` call-ext BIF row is materially ahead of OTP by both
counters. The ordinary cross-module Erlang call retires more instructions but
fewer cycles.

## Subsystem instruction baseline

These quiet-host rows come from `scripts/perf-subsystems.sh` with seven
repetitions. The counter rows use the later seven-round interleaved candidate
campaign, with a same-binary boot sample for every workload process.

| Workload | DREAM instructions | OTP instructions | Instruction ratio | Cycle ratio | Note |
| --- | ---: | ---: | ---: | ---: | --- |
| socket receive, binary | 2.327 B | 3.817 B | 0.61 | 0.42 | Boot-sensitive |
| TLS record | 1.661 B | 3.044 B | 0.55 | 0.45 | Boot-sensitive |
| zlib codec | 2.353 B | 2.551 B | 0.92 | 1.07 | Boot-sensitive |
| ETF round trip | 12.790 B | 2.726 B | 4.69 | 7.90 | Term construction and copying |
| timer churn | 4.518 B | 1.411 B | 3.20 | 2.76 | Boot-sensitive, fix retained |
| socket receive, list | 362.725 B | 7.518 B | 48.25 | 31.16 | List construction and GC |
| binary parse | 47.174 B | 2.731 B | 17.27 | 21.18 | Shared bit-match command engine |
| counters add, +S1 | 12.574 B | 2.959 B | 4.25 | 3.44 | Retained direct checked lowering |
| counters add, +S4 | 12.553 B | 2.972 B | 4.22 | 4.44 | Helper and term residual |

The load-tolerant [passive socket list and GC observer](runs/socket-list-gc-observer-2026-08-02.md)
attributes the list row to exactly 60,000,000 cons constructions followed by
essentially one complete 120,000,000-word spine move. It rejects repeated
evacuation and routes the next candidate to the builder and ownership boundary.

The TLS row is not a bulk-throughput claim: one short connection gives the
handshake a large share of the sample. Use a sustained transfer workload before
making a TLS throughput decision.

The timer signal-queue fix retains its July 17 result. The checked unique
match-context projection reduced the binary-parse row by 44.1% of DREAM
instructions and improved its cycle ratio by 52.8% from the August 1 baseline.
Its Criterion A/B is 5.26 times faster than the former generic copy-on-write
projection. Small shifts in boot-sensitive rows are not regression evidence.

**Two rows in this table have moved a long way since it was taken, in opposite
directions.** Re-measured on 2026-08-19 with the same rig and the same row
definitions, binary parse is 139.013 B instructions and 50.74x OTP, against the
47.174 B and 17.27x above; socket receive, list is 38.392 B and 5.11x, against
362.725 B and 48.25x. Both movements are DREAM-side: the same run reproduces
this table's OTP column to within 0.33% and 0.03% on those two rows. The
socket-list row's former repeated-GC-evacuation reading no longer describes a
5.11x row, and that improvement is still unattributed. Treat the two DREAM cells
above as superseded until a full rebaseline replaces the table. Evidence:
[jit-less-comparator-2026-08-19.md](runs/jit-less-comparator-2026-08-19.md).

The binary-parse regression is attributed. It is two deliberate correctness
commits, not one, and one of them costs nothing by itself. Preserving the BEAM
compiler's `BsStartMode` distinction removed a resume-in-place short circuit and
costs 1.552x on this row, with and without the JIT. Charging one reduction per
call rather than per instruction, which puts the counter 0.25% from OTP's,
costs another 1.759x, and none of that is interpreter work: built without the
JIT the two sides of that commit are 1.3% apart. What moved is
`Process::jit_pick_slot`, whose demotion constants were calibrated when a
reduction was roughly an instruction. Evidence:
[binparse-regression-bisect-2026-08-19.md](runs/binparse-regression-bisect-2026-08-19.md).

Those constants are now recalibrated, and half the row came back. Demoting
after six idle slots rather than three, and re-arming after 128 rather than 64,
takes binary parse from 139.011 B instructions and 50.73x OTP to 68.287 B and
24.92x. The idle threshold is set from a measured quantity: the row's parse loop
spends exactly five consecutive slots outside native code between walks, so any
threshold at or below five threw it out of the JIT once per iteration. Seven CPU
rows do not move. VM boot pays 3.4% and four subsystem rows pay between 0.3% and
2.6%, because what a promoted slot costs a JIT-useless process is cold
admission, not the per-call hook: an eightfold change in hook exposure moves
ring and gen_server by 0.03%. The conservative alternative is measured and
recorded rather than merely mentioned. The `bs_start_match` `Resume` lowering,
worth another 1.55x of the same row, stays queued. Evidence:
[jit-demotion-recalibration-2026-08-19.md](runs/jit-demotion-recalibration-2026-08-19.md).

### AOT and JIT attribution

The first matched [AOT and JIT binary-parse
attribution](runs/aot-jit-binparse-attribution-2026-08-01.md) joined one exact
`subsys_binparse:walk/2` definition across retained AOT and live JIT. Both
tiers used the same source identity, ordinary recipe, semantic decisions, and
canonical completed CLIF. The generated body accounted for only 0.65% of AOT
samples and 1.22% of JIT samples. The larger costs were bit-match helpers,
match-context handling, and term copying, cloning, and dropping.

Five alternating pairs put AOT at 0.997620 times JIT instructions and 0.992743
times JIT wall time. This is neutral for product and backend decisions. It
rejects a new guard or type-fact consumer for this subject: the whole
generated body is only 0.65% of AOT and 1.22% of JIT samples, so no guard
could gain more than that, which does not pay for the added compiler code. Future binary-parse work belongs at the bit-match context and term
ownership boundary, not in speculative native specialization.

The ownership repair validates that routing. A repeated generated campaign
put retained AOT at `0.999943` times matched generated fallback instructions
for binary parsing. Its startup-to-ready median was 43.960 ms versus 41.585 ms
for fallback, so AOT does not improve that startup boundary. Post-repair
profiles remove `copy_into` and `clone_leaf` from the reported hot set and put
the shared command engine at 57.58% of AOT and 45.62% of JIT samples. The next
exact shared-Rust specialization saved only 0.05% of interpreter instructions
and 0.15% of JIT instructions, so it is rejected. Its 12.79% JIT cycle
improvement was not kept under an earlier retain rule that also required an
instruction gain; that rule no longer applies, so it is open for re-evaluation.
Backend-specific fixed-field lowering and an SSA cursor remain closed for this
subject.

The retained startup and multi-VM matrix separates native execution value from
boot. At N=20 with the minimal runtime, AOT uses 77.93% fewer instructions and
49.01% fewer cycles than interpretation by the warm boundary. At ready, it is
within 0.09% of interpreter instructions. The OTP profile instead pays 4.53%
more AOT instructions and 7.00% more cycles at ready. The same overhead appears
in the dynamic-JIT and process-per-VM controls. Current AOT is a hot-code win,
not a time-to-first-boot accelerator. Clone versus fresh bundle construction
does not clear a reuse gate, so archive and catalog reuse remain unimplemented.
Exactly 636 dynamic native completions and 9 cache insertions recur per VM
before OTP ready, which opens diagnostic boot-closure coverage and
publication-contract research. Loader-integrated runtime AOT remains gated on
that inventory.

The load-agnostic `cargo xtask native-text-corpus` packet now joins that exact
boot inventory with sorted named BEAM roots and relative lists, then observes
each load-order candidate through real object emission, P1 load, P2 seal, and
final drop. It reports declarations, actual mapped and retained bytes,
lifecycle counters and conservation, provider/compiler/build/host provenance,
duplicate parseable module generations, distributions, and a checked
conservative coexistence high-water without requiring a quiet host. Missing
actuals, saturated dependent accounting, or unavailable build, host, or page
evidence makes that high-water typed unavailable. The committed small golden
validates the measurement boundary; it is not representative product-corpus
evidence. The representative run over the complete pinned OTP installation
plus one generated application observes 1,356 distinct modules, including 921
complete native artifact lifecycles, 427 modules with no native definitions,
and eight typed compiler fallbacks. It selects fixed, zero-allocation
per-artifact byte
declarations and VM-local byte reservations. Because the corpus is sequential,
the concurrency and waiter limits are explicit conservative admission policy,
not measurements. The P3 store and every publication or invocation route
remain absent. See
[the native-text production-envelope evidence](runs/native-text-production-envelope-2026-08-09.md).

The exact counter follow-up is the first large positive shared-code-generation
result from this cycle. One compiler-produced `counters:add(Ref, 1, 1)`
self-tail window now calls the shared checked semantic seam directly. Relative
to matched pre-candidate binaries, it removes 79.38% of JIT instructions and
78.93% to 78.94% of AOT instructions. Median cycles improve by 71.38% to
76.17%. The exact observer records one completing native Entry after eight
interpreter warmup calls, with no deoptimization or interpreter trampoline.
The linked AOT executable retains and executes the same Entry shape.

The improvement moves the remaining owner. Post-candidate JIT profiles put the
checked helper closure, `Term::clone`, and `drop_word` at 85.70% to 86.50% of
instruction self. `dispatch_resolved_mfa` falls from roughly 12% to below
0.1%. Further counter work belongs at checked-helper validation, atomic work,
and term ownership, not the resolved-MFA transition that this candidate
removes.

### What the JIT is worth, and what a JIT-less build costs

Slice 5b disables every generated route, so the shipped binary loses its
default-on JIT until a post-C3 C5 product reopens native execution and earns its
own default decision. That interval was priced against these same CPU rows, one
variable changed and the collector arm held at `unsafe-arena`, comparing the
shipped build with a build carrying no `unsafe-jit` feature at all.

| Row | DREAM/OTP with the JIT | DREAM/OTP without it | Instruction cost |
| --- | ---: | ---: | ---: |
| tail-call chain | 0.53 | 58.9 | 111.2x |
| fib | 1.16 | 70.5 | 60.6x |
| mutual recursion | 1.22 | 70.9 | 58.3x |
| call_ext BIF | 0.65 | 27.9 | 43.0x |
| call_ext | 2.42 | 83.2 | 34.4x |
| sieve | | | 1.39x |
| gen_server | 13.05 | 13.8 | 1.06x |
| ring | 6.04 | 6.4 | 1.06x |

Both ratio columns come from that run's own same-session OTP measurement, which
reproduces the CPU baseline table's OTP column above to within 1.42% and mostly
within 0.1%. The DREAM side has moved since that table was taken, most visibly
on tail-call chain and ring, so read the two ratio columns here against each
other rather than against the CPU baseline table.

The interpreter alone runs at 28x to 83x OTP on dispatch-bound code, broadly the
band the interpreted-library-code and `compile:forms/2` rows already occupy. The
low end is call_ext BIF, where OTP is itself doing real O(n) work in
`erlang:++/2`. The rows that read at or better than OTP today do so because of
the JIT.

The cost is not uniform. It falls entirely on dispatch-bound execution: tight
self and mutual recursion, tail-call chains, and cross-module call loops.
Rows dominated by term construction and GC (sieve, 1.39x), by process and
message machinery (ring and gen_server, 1.06x), or by module loading (both CLI
one-liners, within 3%) do not move. Compile-heavy work gets 35% cheaper, because
the JIT was already losing there. On a quiet host the wall-clock ratios are
larger than the instruction ratios on the call rows (call_ext BIF 85.7x
task-clock against 43.0x instructions), so a timing harness sees more than the
counters predict. The record is
[jit-less-interval-2026-08-19.md](runs/jit-less-interval-2026-08-19.md).

The subsystem, daemon and application-compiler rows were then measured the same
way, so the three tiers have a like-for-like comparator too. Same arms, same
collector arm, boot or control subtracted, median of five interleaved rounds for
the subsystem and daemon rows and three for the application rows.

| Row | With the JIT | Without it | Instruction cost |
| --- | ---: | ---: | ---: |
| daemon fib, +S1 to +S4 | 2.585 B to 2.590 B | 124.102 B to 124.114 B | 48.0x |
| counters add, +S1 and +S4 | 11.896 B | 59.778 B | 5.03x |
| daemon mixed, +S1 to +S4 | 64.965 B to 65.466 B | 190.442 B to 190.876 B | 2.92x |
| binary parse | 139.013 B | 153.122 B | 1.10x |
| EEx-200 | 84.039 B | 91.646 B | 1.09x |
| timer churn | 4.885 B | 5.250 B | 1.07x |
| daemon ping-pong, +S1 to +S4 | 61.065 B to 61.592 B | 64.538 B to 65.024 B | 1.06x |
| Plug.Debugger | 298.511 B | 312.733 B | 1.05x |
| TLS record | 1.630 B | 1.640 B | 1.01x |
| socket receive binary, socket receive list, zlib codec, ETF round trip | | | 1.00x |
| Mix app rebuild | 47.745 B | 41.213 B | **0.86x** |
| `elixir` boot | 9.153 B | 6.814 B | **0.74x** |

Twenty-one further rows turn the two-regime reading above into a spectrum
ordered by how much of a row is a tight interpreted BEAM loop. Rows whose work
happens in Rust BIFs do not move at all; rows that are almost entirely a BEAM
loop fall off the cliff; `counters add` and the daemon's deliberately mixed row
sit in between. The gain regime is larger than the compile row alone suggested:
a real Mix application rebuild is 14% cheaper without the JIT and 20% cheaper
with admission denied in the same binary, and an Elixir boot is 26% cheaper,
all of it the VM-global cache invalidation described under the application
tier. On a quiet host the daemon `fib` row's task-clock ratio is 55.7x to 60.8x
against 48.0x on instructions, so a timing harness or a test deadline sees more
than the counters predict there as well. The record is
[jit-less-comparator-2026-08-19.md](runs/jit-less-comparator-2026-08-19.md).

The same sweeps establish a measurement rule worth reusing: `instructions:u` on
this host is invariant to load. Cell medians taken at a one-minute load average
of 294 and at 3 agree to within 0.019% across 24 CPU cells, while task-clock on
an unchanged instruction count moved by a factor of 3.3 over the same range. The
comparator run reproduces that on 46 subsystem and daemon cells across a loadavg
range of 5.5 to 167, worst disagreement 0.299% once `timer churn` is excluded.
An instruction A/B does not need a quiet box; a time A/B does. The exception is
worth knowing: `timer churn` arms its timers against a fixed 300 ms deadline, so
under load it genuinely does different work and its instruction count moves by
11% to 14%. Instructions are invariant when the work is fixed, not
unconditionally.

## Wall-clock microbenchmarks

The maintained throughput harness reported these boot-subtracted DREAM to OTP
compute ratios with eleven repetitions. Every workload returned the same
result on both VMs.

| Workload | DREAM compute | OTP compute | Ratio | 1.5x bar |
| --- | ---: | ---: | ---: | --- |
| ring | 63.13 ms | 14.64 ms | 4.31 | fail |
| sieve | 163.14 ms | 10.94 ms | 14.92 | fail |
| factorial | 1,211.85 ms | 615.03 ms | 1.97 | fail |
| fib | 48.75 ms | 50.36 ms | 0.97 | pass |
| gen_server | 159.51 ms | 10.59 ms | 15.06 | fail |
| mutual recursion | 14.45 ms | 12.22 ms | 1.18 | pass |
| tail-call chain | 108.51 ms | 102.40 ms | 1.06 | pass |
| call_ext | 39.44 ms | 28.93 ms | 1.36 | pass |
| call_ext BIF | 13.17 ms | 33.23 ms | 0.40 | pass |

The BIF wall row is close to DREAM's 48.14 ms start-up subtraction floor, so
the larger counter row is the authoritative signal. The full run record also
contains current DREAM-only Criterion anchors for BIF dispatch, list search,
and map iteration.

## Memory and startup

- The predecessor to `scripts/perf-process-density.py` measured 5.0 KiB per
  process at 10,000 DREAM
  processes, compared with 2.5 KiB on OTP. At 1,000 processes, allocator and
  page quantization produced 7.7 KiB and 3.1 KiB. These are historical rows
  from the retired fixture and are not comparable to the current bounded,
  status-probed fixture without a fresh retained campaign.
- The full cold-start campaign measured scheduler initialization at 0.521 ms,
  synthetic kernel boot to ready at 129.6 ms, and disk boot to ready at
  149.3 ms. The historical synthetic `<100 ms` bar fails.
- BootImage activation measured 170.5 ms at the integrated embedded boundary,
  versus 156.6 ms with the image disabled. At the public embedded CLI
  boundary it measured 289.013 ms versus 245.465 ms, with OTP at 95.189 ms.
- The enabled full-evidence row retires 1.382 billion instructions and 0.644
  billion cycles with 130,816 KiB peak RSS. The image-disabled control retires
  1.132 billion instructions and 0.488 billion cycles with 103,608 KiB peak
  RSS. Current AOT machinery is a hot-code tool, not a startup accelerator.

Startup and process-memory figures remain host-sensitive. The campaign uses a
warm page cache and is not a first-access latency guarantee.

## Scheduler scaling

The last migration-era Phoenix saturation curve used the locked assembled
Tokenboard host, 32 clients, pipeline depth 8, and matched scheduler counts.
Every request completed without an error. It is retained as historical evidence
until a fixed-residency campaign replaces it.

| Schedulers | DREAM requests/s | Scale from DREAM +S1 | OTP requests/s | OTP/DREAM throughput |
| ---: | ---: | ---: | ---: | ---: |
| 1 | 2,302.3 | 1.00x | 46,969.0 | 20.40x |
| 4 | 66.9 | 0.03x | 138,102.6 | 2,064.31x |
| 8 | 39.1 | 0.02x | 221,034.8 | 5,653.06x |
| 16 | 33.2 | 0.01x | 198,055.1 | 5,965.52x |

This table records the retired migration implementation. It is a real reversal
from the older scaling result, not a missing or failed measurement. A +S4
diagnostic found normal VM operation, zero request errors, short handler body
times, and 325 cross-scheduler migrations. A requested two-second load took 9.3
seconds to drain. Current fixed-residency measurements must be recorded as a new
campaign rather than compared as if movement were still enabled.

The subsequent
[fixed-work scheduler observer](runs/phoenix-fixed-work-scheduler-observer-2026-08-02.md)
executes exactly 3,200 round trips per VM. Fast-resume attempts, accepts, and
declines are all zero at +S1, +S2, and +S4, which rejects the registered-socket
fast-resume veto as the owner of this Phoenix path. Disabling serving-time
stealing restored +S2 and +S4 to approximately +S1 throughput, identifying the
retired serving-time steal and migration policy as the owner of essentially the
full observed reversal. A separate approximately 6.5x to 7.2x fixed-work gap
remains for the normal-slot process and message ladder. A repeated +S2 row logs
1,492 migrations, approximately 0.466 per request, while a matched one-request
control logs zero. July's healthy +S4 gate logged roughly 15,000 to 17,000
migrations, so raw volume was not causal by itself. The observer rates are
historical diagnostics and do not replace a new pinned-residency baseline.

The current mixed application basket also completed with zero errors at +S1,
+S4, and +S32. Its aggregate latency ratios are 2.21, 2.10, and 2.09. Fanout
is the dominant gap, with p99 ratios of 12.14, 7.72, and 7.87.

## Distribution

`scripts/perf-dist-throughput.sh` measured 44,294.86 small-message round trips
per second on DREAM and 69,265.51 on OTP, a 1.56 throughput ratio. Large
messages measured 12,766.35 and 25,644.97 round trips per second, a 2.01
ratio, with DREAM sustaining 3.347 GB/s. DREAM's small-message RTT was 21 us
p50, 27 us p95, and 36 us p99. Two-daemon EPMD registration and listener
formation took 110.0 ms. The bounded bare-daemon responder probe confirms that
the listener accepts its peer but cannot answer legacy `rex` calls until an
OTP release is booted.

## Rust interop boundary

The full baseline refreshes the native-boundary medians. Raw and typed
gen_servers cost 32.300 us and 32.939 us for the control request, while async,
thread, and fiber callbacks cost 30.888 us, 32.850 us, and 42.675 us.
`send_owned` reduces deep-list delivery from 51.665 us to 6.2811 us, while the
small and shared-binary rows remain near parity. Use
`just native-boundary-bench` for the maintained smoke measurement. The codec,
resident service, and cross-runtime comparison rules are described in
[Performance at the Rust and BEAM boundary](../reference/rust-sdk/performance.md).

The observational native-cost campaign classifies `binary:encode_hex/1` as
growing physical work: about 648 fixed instructions plus 23.303 instructions
per input byte over the tested range, with R squared `0.9999998908`. Its
explicit authoritative reduction policy remains unchanged, and the evidence
packet emits no policy recommendation.

The second campaign classifies `erlang:term_to_binary/1` as growing over
proper lists: about 3,360 fixed instructions plus 248.826 instructions per
list cell over 0 through 4,000 cells, with R squared `0.9999868238`. The 0
through 1,024-cell sensitivity fit also passes at `0.9998339904`. Its explicit
authoritative cost of 1 remains unchanged, and the evidence packet emits no
policy recommendation.

## Jiffy native path

The current split record is
[Jiffy encode and decode, measured separately](runs/jiffy-split-2026-07-15.md).
At roughly 23 KiB, encode is 1.30x OTP instructions and 1.88x cycles, within the
2x Jiffy guidance. The latest decode follow-up is 4.09x instructions and 4.83x
cycles. Batching parser phases to the existing scheduler-slice limit reduced
the current-tree 23 KiB row by 12.31% in instructions and 17.07% in cycles.
The earlier small-call loaded-module lookup problem is fixed; current profiles
point to general term construction, result ownership, and GC live-box tracking.
The old combined Jiffy ratio predates the direct parser and should not be used.

## Application compiler workload

The current EEx-200 probe retires 94.986 billion instructions and 17.344
billion branches with a 13.743-second median. Plug.Debugger retires 332.739
billion instructions and 58.133 billion branches in 24.994 seconds. These are
17.0% and 15.9% more instructions than the previous maintained rows, but they
are not a same-workload regression: the previous probes used Elixir
1.20.0-rc.6 and the current probes use Elixir 1.20.2 with its expanded type
inference work.

The historical three-round Mix probe measured a 6.217-second DREAM median and
a 0.329-second OTP median, an 18.90x ratio. Its honest boundary is a fresh-VM
app rebuild, not application compilation alone: every sample starts Elixir and
Mix, loads compiler modules, discovers manifests, and recompiles the app after
only its build directory is removed. The separate 45 ms DREAM versus 106 ms
OTP boot proxy runs different subjects and cannot subtract that surrounding
Elixir/Mix work.

A single Erlang module through `compile:forms/2` is the same gap without the
surrounding flow. In a warm VM on an embedded OTP profile, with boot and
compiler-chain first-load subtracted, one 58-line module costs 2.738 billion
instructions against OTP's 41.7 million: a 65.6x instruction ratio, 45.8x on
cycles and 41x on task-clock. That sits inside the interpreted-library-code band
rather than above it, so the compiler is not a distinct problem from ordinary
Erlang throughput. First-load of the compiler chain out of the embedded archive
is 2.97x OTP's off the filesystem and pays once. The record is
[erlang-compile-forms-attribution-2026-08-19.md](runs/erlang-compile-forms-attribution-2026-08-19.md).

About 40% of that compile is the JIT reacting to module loading rather than
compiling Erlang. Interleaving one `code:load_binary/3` between compiles makes
the JIT cost 66.3% more instructions than an admission-off control in the same
binary; without the load, the same admission on the same functions costs 2.1%.
The difference is that `CraneliftLeafJit::sync_epoch` clears the whole cache
whenever the VM-global code-load epoch moves, and every module publication moves
it, so the same 218 compiler functions are recompiled about eleven times each.
Raising the hotness threshold only reduces the loss by admitting less, and the
setting that reaches the interpreter floor compiles nothing at all. The
admission threshold is not the defect; scoped invalidation is the open work. The
record is
[jit-admission-and-invalidation-2026-08-19.md](runs/jit-admission-and-invalidation-2026-08-19.md).

These rows now have a JIT-less comparator, and it is the tier where removing
the JIT wins. Re-measured on 2026-08-19 against the current Elixir 1.20.3 pin,
EEx-200 and Plug.Debugger are within 6% either way of their JIT-on cost, but a
fresh-VM Mix application rebuild is 14% cheaper without the JIT feature and 20%
cheaper with admission denied in the same binary, and an `elixir` boot is 26%
cheaper. All of it is the VM-global cache invalidation described above, at
real-workload scale rather than on the `compile:forms/2` probe. The record is
[jit-less-comparator-2026-08-19.md](runs/jit-less-comparator-2026-08-19.md).

The maintained sampler now interleaves DREAM and OTP, retains raw samples,
pins matching scheduler counts, verifies the exact generated module and
artifact set, and measures an already-built fresh-VM no-op through the same
launcher. A same-VM warm rebuild remains a separate measurement boundary: it
needs a dedicated driver that re-enables Mix compiler tasks and invalidates
manifests while proving a complete rebuild, rather than accidentally measuring
Mix's task cache.

## Open performance work

The current measured gaps are:

- process and message machinery in ring and gen-server workloads;
- term construction and copying in ETF, list socket delivery, and the retained
  counters helper boundary;
- Jiffy decode term construction, result ownership, and GC live-box tracking;
- binary parsing remains above OTP, but the tested shared-command
  specialization does not clear its instruction gate;
- native-tier setup adds roughly 4.5% instructions and 7% cycles to the
  measured OTP ready boundary for both AOT and dynamic JIT;
- large-message distribution throughput, which is 2.01x slower than OTP;
- Phoenix fanout latency and its excess reductions;
- saturated cross-scheduler application delivery, where the assembled host
  collapses above +S1 despite zero request errors;
- application compiler throughput, including a same-version rebaseline to
  replace the 15.9% to 17.0% cross-version instruction comparison;
- JIT cache invalidation, which is VM-global on a content-addressed cache and
  costs 66.3% of instructions on a compile-plus-load loop while suppressing
  admission entirely during boot;
- binary parsing, which is 2.95x more expensive than the August 2 row above and
  unattributed; and
- the wall-clock, memory and startup, scheduler-scaling, distribution, Rust
  interop and Jiffy tiers still have no JIT-less comparator. The CPU, subsystem,
  daemon and application-compiler tiers do.

Implementation work belongs in [the backlog](../process/backlog.md). Experiment
notes should explain a measured decision; this page should remain a compact
description of the latest baseline.
