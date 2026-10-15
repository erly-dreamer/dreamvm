# Native resource final-release monitor cleanup

Select the allocation's immutable DOWN-callback predicate before cancelling
allocation monitors. Types without that callback cannot install monitors, so
final release avoids one finalizers-mutex acquisition, an absent allocation-index
lookup and an unchanged monitor-presence store. DOWN-enabled allocations retain
the original cleanup, racing-exit and finalizer behavior. No allocation layout
or retained owner changes. This private implementation change needs no public
API or behavior documentation.

## Workload and qualification

The maintained owning `native_resource::drop_perf::fixed_work` driver uses real
`NativeResourceArc` allocations and type leases, canonical distinct references,
actual monitor admission/cancellation, and actual finalizer queue publication
and draining. It covers plain u64, Rust Drop-only, custom destructor without
DOWN, DOWN-enabled without a monitor, and DOWN-enabled with a live monitor.
One/four owners share the same VM resource domain, pinned to CPU 2 or CPUs 2–5
on the cpu_core PMU. Populated cases retain 64 unrelated live allocation monitors
throughout churn. Per-owner counters verify every Rust Drop/custom destructor
exactly once and no retained counter owners after draining.

A unit-level liveness provider owns one canonical PID, removes its alive state
before forwarding the real domain exit hook, and retains the domain binding.
Only the 64 retained background allocations may produce DOWN callbacks after
churn. That check alone cannot prove prompt cancellation: dead Weak entries
would also produce no callback. A separate untimed regression captures an
allocation's genuine monitor token/key, drops its final owner while the target
is still alive, and immediately verifies that demonitoring fails because the
entry is already absent. Both measured peers pass this guard.

This is typed-resource create/final-release work, including bounded periodic
finalizer draining for nontrivial payloads. It does not encode resource terms,
execute runtime NIFs or measure whole application behavior. Callback functions
use no environment API, so they reuse the existing empty unit callback env.
The corrected fixture retains the scheduler Notify strongly through churn and
exit/draining, verifying its final strong count. No scheduler is awaiting it:
these rows include live notification publication with coalesced permits and
explicit drains, not scheduler wake-to-drain latency.

Every row uses ordinary default-release owning-crate executables, the System
allocator and matching dependencies/features/toolchain. Seven alternating
pinned A/A pairs precede seven alternating A/B pairs. Builds and timing are
serialized. CPU is wait4 child user plus system time; userspace instructions
and cycles include the common launcher. Raw perf task-clock, environments,
outputs, medians and ranges remain in the packet. Work is total across owners.

The corrected baseline and private peer share committed source. A test-only
compile-time environment override reconstructs the original unconditional
cleanup; absence selects the immutable predicate. Normal production already
uses that predicate. The override is deleted before final acceptance and final
production checks. Exact source trees, compiler environment, executable hashes,
commands, outputs and counters are in the
[index](resources-native-drop-2026-10-15.json) and compressed raw sidecar.
Replay the ordinary `cargo test -p dreamvm-resources --release --lib --no-run
--message-format=json` build using the source revision's recorded compile-time
environment, then its row's recorded runtime environment and arguments.

## Results and trade

With a live notifier, the twelve-row private comparison improves plain
create/final-release CPU by 13.191%/15.485% with an empty monitor table and
12.981%/22.946% with 64 retained monitors for one/four owners. Rust Drop-only
improves 6.114%/15.900%; the populated custom-destructor case improves
6.060%/10.491%. Four-owner Rust Drop/custom A/A CPU shifts are +2.730%/+2.025%;
retain the raw ranges rather than treating every sample as noise-free.

DOWN-enabled controls disclose the new predicate's cost. Empty-DOWN CPU is
+0.333%/-0.346% (A/A +0.013%/-0.450%); cycles are +0.209%/-3.658%.
Live-monitor CPU is -0.361%/+1.742% (A/A -0.503%/+0.434%); cycles are
-0.013%/+2.251%. Accept that explicit four-owner monitored-path cost for the
measured savings on no-DOWN types and the invariant-based omission of impossible
cleanup. This does not assume an application frequency/mix or establish parity.

Eight final ordinary-production controls run one million operations each.
Populated plain CPU improves 13.191%/19.902% for one/four owners; four-owner
Rust Drop/custom improve 14.634%/15.838%. Their A/A CPU shifts are -2.733%/+3.401%.
Final empty-DOWN costs are +1.087%/+1.217% CPU (A/A -0.157%/+1.080%) with
+0.880%/-3.625% cycles. Final live-monitor costs are +0.039%/+0.469% CPU
(A/A -0.235%/-0.583%) with +0.202%/+2.630% cycles. Retain these costs and the
private peer's different medians; overlapping A/A ranges do not establish
unchanged timing. Selection favors the measured no-DOWN savings and explicit
immutable invariant, without predicting the mix of resource types in an app.

## Exploratory and excluded sources

Twelve earlier rows used the same lifecycle but did not retain the attached
Notify strongly. The domain only stores Weak notifiers, so those rows omit
normal finalizer notification publication; they remain exploratory and do not
qualify the corrected fixture. Their no-DOWN CPU gains range from 6.330% to
16.426%. DOWN-empty CPU is +0.394%/+0.394%, with +0.231%/+3.266% cycles;
DOWN-live CPU is +0.899%/-1.436%. Keep those observations separate from the live
notifier campaign and do not infer head-to-head effects by subtracting ratios.

An earlier large warm run correctly refused an ordinary reference when its
sequence crossed reserved marker bits in the second reference word. The fixture moved the
sequence to the unrestricted final word, retaining owner separation and zero
marker bits. No decision-bearing timing row uses either invalid-large-fixture
binary. Both corrected peers share the fixed reference fixture and immediate
monitor-retirement guard. All source checkpoints remain in branch ancestry;
no temporary selector remains in final resources source.

## Counter results

Deltas are percentages relative to each matching baseline. The index contains
all medians/ranges; the table includes the separate exploratory campaign.

| Campaign | Type | Retained monitors | Owners | Work | Instructions | Cycles | CPU | A/A CPU |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| no-notifier-exploration | plain | 0 | 1 | 500000 | -23.664 | -10.467 | -11.941 | -0.193 |
| no-notifier-exploration | plain | 0 | 4 | 500000 | -26.068 | -8.468 | -15.212 | +0.408 |
| no-notifier-exploration | plain | 64 | 1 | 500000 | -23.643 | -10.789 | -12.868 | -0.058 |
| no-notifier-exploration | plain | 64 | 4 | 500000 | -26.110 | -9.780 | -16.426 | -0.993 |
| no-notifier-exploration | rust-drop | 0 | 1 | 500000 | -15.000 | -5.932 | -6.381 | -0.012 |
| no-notifier-exploration | rust-drop | 0 | 4 | 500000 | -15.226 | -6.761 | -13.779 | -0.566 |
| no-notifier-exploration | custom | 64 | 1 | 500000 | -14.791 | -5.945 | -6.330 | -0.378 |
| no-notifier-exploration | custom | 64 | 4 | 500000 | -15.189 | -9.049 | -14.129 | +3.290 |
| no-notifier-exploration | down-empty | 0 | 1 | 500000 | +0.204 | +0.231 | +0.394 | +0.692 |
| no-notifier-exploration | down-empty | 0 | 4 | 500000 | -0.031 | +3.266 | +0.394 | +0.545 |
| no-notifier-exploration | down-live | 64 | 1 | 500000 | +0.052 | +0.890 | +0.899 | +0.045 |
| no-notifier-exploration | down-live | 64 | 4 | 500000 | +0.036 | -2.370 | -1.436 | +0.855 |
| live-notifier | plain | 0 | 1 | 500000 | -23.648 | -10.871 | -13.191 | -0.045 |
| live-notifier | plain | 0 | 4 | 500000 | -25.991 | -8.780 | -15.485 | +2.627 |
| live-notifier | plain | 64 | 1 | 500000 | -23.639 | -10.960 | -12.981 | -0.210 |
| live-notifier | plain | 64 | 4 | 500000 | -26.000 | -15.966 | -22.946 | -0.133 |
| live-notifier | rust-drop | 0 | 1 | 500000 | -14.335 | -5.655 | -6.114 | +0.036 |
| live-notifier | rust-drop | 0 | 4 | 500000 | -14.396 | -8.719 | -15.900 | +2.730 |
| live-notifier | custom | 64 | 1 | 500000 | -14.159 | -5.647 | -6.060 | -0.178 |
| live-notifier | custom | 64 | 4 | 500000 | -14.424 | -7.173 | -10.491 | +2.025 |
| live-notifier | down-empty | 0 | 1 | 500000 | +0.219 | +0.209 | +0.333 | +0.013 |
| live-notifier | down-empty | 0 | 4 | 500000 | +0.234 | -3.658 | -0.346 | -0.450 |
| live-notifier | down-live | 64 | 1 | 500000 | +0.055 | -0.013 | -0.361 | -0.503 |
| live-notifier | down-live | 64 | 4 | 500000 | -0.088 | +2.251 | +1.742 | +0.434 |
| production | plain | 64 | 1 | 1000000 | -25.892 | -12.214 | -13.191 | +0.061 |
| production | plain | 64 | 4 | 1000000 | -28.598 | -12.039 | -19.902 | +3.160 |
| production | rust-drop | 0 | 4 | 1000000 | -15.348 | -10.902 | -14.634 | -2.733 |
| production | custom | 64 | 4 | 1000000 | -15.106 | -8.977 | -15.838 | +3.401 |
| production | down-empty | 0 | 1 | 1000000 | +0.218 | +0.880 | +1.087 | -0.157 |
| production | down-empty | 0 | 4 | 1000000 | +0.268 | -3.625 | +1.217 | +1.080 |
| production | down-live | 64 | 1 | 1000000 | +0.046 | +0.202 | +0.039 | -0.235 |
| production | down-live | 64 | 4 | 1000000 | +0.116 | +2.630 | +0.469 | -0.583 |

## Validation and review

Owning formatting, all-target clippy and 303 tests including doctests pass.
Both corrected live-notifier peers pass the immediate-retirement guard and
20 fixture combinations each. Three focused Rustler consumers pass for final-owner custom callback plus
ordinary drop, Drop-only finalization, and DOWN callbacks in the selected
callback arena. The final production file is byte-identical to the production
source used for those consumer checks; later corrections change only the
maintained test fixture. Source/hash agreement is retained in the raw artifacts.

Fresh-eyes review checked the immutable registration/admission implication,
final-drop/exit custody, immediate cleanup regression, notifier lifetime,
reference marker bounds, source cleanup and consumer-source agreement.
Independent packet review verified all 32 timing rows, seven source trees and
executable hashes, table values and 44 artifact hashes before finding closure.
No whole-suite sweep was run.
