# Owned-input grouping index rejection

Reject invocation-local generic grouping indexes. Large independent-backing
and distinct-literal-root batches improve, but confirmed shared, mixed and
small controls cost more CPU. The gains do not pay for common-path penalties,
additional scratch and index complexity. Retain the existing linear grouping;
no producer split, new threshold or further kernel revision is selected.
These are complete Term component consumers, not whole-runtime recovery or
input-frequency evidence.

## Candidates and products

The experiment compares identical source with the direct default-off
`owned-input-grouping` feature disabled or enabled. First-seen source and root
ordinals remain in the original vectors. Index capacity reserves are fallible;
keys retain exact backing/persistent-purpose or activation identity. Literal
root aliases retain their original lineage checks. No second runtime owner is
introduced. The three campaigns are separate frozen comparisons:

| Campaign | Source | Change | Initial rows | Extended controls |
| --- | --- | --- | ---: | ---: |
| Initial | `ce677ef2c695dba103edce3ac2847269f21b4bdb` | Optional indexes promote at the 64-entry boundary before determining a miss | 72 | 8 |
| Miss-only | `d37fb33143940599383df373c6f17145d89f2f8f` | Promote on the 65th distinct miss after validation and vector reserve; retire indexes before output construction | 72 | 12 |
| Final geometry | `29fbdf9290284a5692d5ace25918289a546752b9` | One invocation-local composite literal-root table, restoring the original group layout | 72 | 10 |

Each initial row runs seven A/A and seven interleaved A/B pairs. Extended
controls run twenty-one further pairs of each phase. The final initial commands
multiply each original repetition count to target at least 150 ms of baseline
child CPU using the earlier baseline measurement; extended commands target
300 ms. There is no separate timed calibration. Final `commands.json` retains
inherited `calibration_*` fields from the initial campaign and an inherited
`repetitions` field; those describe earlier preparation, not final calibration
or the final repetition operand. The final operand is in `comparison_command`:
the original fixed count is multiplied by the ceiling of the target milliseconds
divided by that row's miss-only baseline A/B median child CPU. Packet metadata
annotates these inherited fields without rewriting the original raw records.
Earlier short campaigns retain
their own repetition counts and cannot substitute for the final confirmation.

Ordinary release products use Rust 1.95.0, opt-level 3, no debug assertions or
overflow checks, and library `test=false`. The normal provider is observed
Jemalloc under the Processes origin on a cacheless host thread. System products
are separate controls. Baseline features include only the grouping consumer
and, for the normal provider, `jemalloc-provider`; candidates additionally
enable `owned-input-grouping`. Neither ordinary pair enables test observation
or allocation counting. The separate resource pair is an instrumented System
libtest and supplies no timing evidence. Erly is pinned at
`5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`.

Final products execute all 36 correctness cases per product: owned and literal
inputs at 1, 3, 32 and 1,024 roles, independent backings, shared roots, distinct
roots, inline controls and the additional owned mixed family. All six products
agree on work digests at the same repetition count, within and across allocator
compositions. Formatting, the focused 18-test nextest filter, strict feature-on
Term all-targets Clippy and diagnostic compilation pass at the final source.
This focused qualification is not workspace preflight acceptance.

## Final measured cost

Timing pins CPU 8 on the AMD RYZEN AI MAX+ 395, with sibling 24 monitored and
the powersave governor. Builds, tests and fixture compilation stop during the
quiet windows. Per-sample CPU snapshots and one-second host monitoring remain
in the raw packet. The comparison records user-mode instructions and cycles,
wait4 child user plus system CPU, peak RSS and completed-work digests. Child CPU
includes complete fixture setup, preparation, validation and retirement plus
startup and teardown. The selected `task-clock` field is wait4 ELF-child CPU;
`perf-task-clock` is retained separately and includes wrapper context time.
Hardware counts include the Python wait4 wrapper and its inherited child, not
only the ELF or grouping kernel.
Do not subtract A/A variation from A/B or infer CPU improvement from instruction
counts alone.

The large-command improvements are real, but do not establish a representative
application mix. These initial final-geometry rows retain seven pairs per phase:

| Provider and 1,024-role case | Instructions | Cycles | Child CPU |
| --- | ---: | ---: | ---: |
| Jemalloc owned independent | -51.955% | -32.840% | -34.657% |
| System owned independent | -55.762% | -43.398% | -45.507% |
| Jemalloc literal independent | -33.379% | -20.231% | -21.103% |
| System literal independent | -41.310% | -27.617% | -28.235% |
| Jemalloc literal distinct | -57.626% | -57.348% | -58.647% |
| System literal distinct | -58.017% | -57.524% | -58.969% |

The extended adverse controls confirm the decision. CPU and A/A columns below
are ratios of medians. The paired interval is a bootstrap interval for the
median of per-pair CPU percentage changes, not an interval for that ratio.
It uses 5,000 resamples, seed 20261021, and sorted order statistics 125 and
4874 (zero based). Every interval excludes zero. All controls have 21 positive
pairs except System owned inline/1, which has 20.

| Provider and case | Instructions | Child CPU | A/A CPU | Paired CPU 95% interval |
| --- | ---: | ---: | ---: | ---: |
| jemalloc owned distinct 1024 | +3.162% | +3.429% | -0.098% | +3.368% to +3.552% |
| jemalloc owned shared 1024 | +3.165% | +3.289% | -0.023% | +3.009% to +3.519% |
| jemalloc owned mixed 1024 | +3.021% | +3.849% | -0.088% | +3.582% to +3.930% |
| jemalloc literal shared 1024 | +14.409% | +2.683% | +0.042% | +1.870% to +2.871% |
| system literal shared 1024 | +14.892% | +7.200% | +0.013% | +6.120% to +7.633% |
| system owned mixed 32 | +2.548% | +6.244% | +0.011% | +5.663% to +6.747% |
| system literal shared 32 | +10.739% | +5.595% | -0.007% | +5.164% to +6.246% |
| jemalloc literal inline 3 | +2.073% | +3.180% | -0.009% | +2.790% to +3.654% |
| jemalloc owned inline 1 | +1.973% | +1.796% | -0.013% | +1.825% to +2.816% |
| system owned inline 1 | +4.224% | +20.324% | -0.639% | +16.943% to +21.346% |

The initial candidate already costs +3.883% Jemalloc owned-shared CPU and
+5.990% Jemalloc literal-shared CPU in extended 1,024-role controls; System
literal-shared/32 costs +6.736%. Miss-only promotion reduces those costs but
does not remove the loss: its extended literal-shared/1,024 controls cost
+2.580% on Jemalloc and +7.003% on System, and Jemalloc owned-mixed/1,024
costs +1.801%. The final geometry removes the per-group layout expansion,
but the final shared, mixed and inline penalties still remain. These are
three different comparisons, not samples pooled into one result.

## Resource geometry and limits

The initial and miss-only literal group builder grows from 32 to 80 bytes
because each group carries an optional HashMap. The final composite table
restores the builder to 32 bytes and changes literal-root entry payload from
16 to 24 bytes. These are actual compiled typed sizes, not hash bucket or
allocator byte measurements. Owned builders retain their existing layout.

Final literal independent/1,024 staging has 32,768 typed shared-vector bytes,
262,144 typed root-vector bytes and 32,768 typed role-vector bytes. The outer
index has 1,792 usable slots and the root index is empty. Literal distinct/1,024
has a single group, 65,536 typed root-vector bytes and 1,792 usable composite
root-index slots. Literal shared/1,024 creates neither index. The resource
comparison adds five allocation/reallocation calls on each of three commands:
owned independent/1,024 grows from 29,743 to 29,748; literal independent/1,024
from 61,489 to 61,494; literal distinct/1,024 from 3,254 to 3,259. The other
33 resource commands retain their original call counts.

All outer indexes and the final composite root table retire before exact output
allocation. The miss-only per-group root indexes retire before their selected
output allocation. Observations report named staging and output phases, with
actual Vec capacities and usable HashMap capacity. Entry payload times usable
capacity is not raw bucket/control allocation size. Total simultaneous peak
scratch is unknown; no memory saving is established. Fixture construction,
preparation, validation and diagnostic stdio all contribute to the resource
allocation scope. Ordinary peak RSS is whole-command evidence, not isolated
index scratch.

## Retained evidence and reopening

The [raw packet](owned-input-grouping-2026-10-21.json.zst) retains all three
campaigns, commands, individual samples, environment and host series, provider
and source manifests, actual Cargo JSON, executable hashes, correctness output,
resource observations and qualification logs. It also retains complete changed
base and candidate file contents and binary-safe source patches for every
candidate, so deleting experiment branches does not destroy the rejected code.
Final product identities are:

| Provider | Baseline SHA-256 | Candidate SHA-256 |
| --- | --- | --- |
| Observed Jemalloc | `ccd3c58697ed8ff10974b1f4a5a96a95abc8b60e2a1da1f10dfa4ca317f2ce80` | `70990e2043ef2856e60ebdc169dff2a14e72a50d34205817ef144a8b40110f50` |
| System | `6147e516e1e5688243d42fdc6690d8994abfc9582571358a39168b573858b668` | `a7f53b8ecbb59b5485faafadbd5a4ed23bf98fb969c4179405a048dc64ff5df7` |

Reopen only for a concrete consumer or a simpler removal of grouping work that
justifies a new matched comparison. Do not revive this generic index kernel,
relabel these component gains as runtime recovery, or infer input frequencies
from the synthetic cases. Documentation effect is maintainer-only; no public
behavior or API change is selected.
