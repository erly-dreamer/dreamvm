# Literal-origin sealing selection

Select an invocation-local first-origin ordinal table for multiple actual
traced nodes, using the existing discovery coordinate index. A single actual
node retains the original exact-word scans. The confirmed large unrelated and
late-match commands use about 81% less child CPU and 74% fewer instructions.
This accepts measured small-command costs and an extra allocation for indexed
traces. These are owning Term libtests, with no whole-runtime, heap-footprint
or real-program input-frequency claim.

## Boundary and decision

The old sealing consumer scans all origins once per traced node to count and
again to select. The selected consumer scans origins once through the existing
qualified coordinate index, checks exact word equality, retains the first
origin ordinal, then emits metadata in discovery order. Foreign-VM rejection,
copy-literal skips, unsupported-family refusal and owner immutability remain.
Temporary allocation refusal precedes output metadata only when selection
needs storage. Actual simultaneous Vec payload capacities contribute to the
existing planner peak; the table retires before word backing allocation.

The single-node exception follows structural work, with no tuned threshold.
A runtime tuple pointing to a selected literal traces two nodes. A runtime
node containing only immediates traces one. The selected implementation keeps
one production authority; the private selector and retired nested-scan control
are deleted after measurement. `direct_copy.rs` already sorts literal words
and binary-searches membership, so the old combined follow-up finding is
retired without attributing any new direct-copy change to this work.

The universal-index precursor is rejected. Its separate confirmation shows
roughly +59% CPU and +70% instructions for a single unrelated runtime node
with 1,024 origins. Its large-input gains do not excuse that cost. The revised
confirmation still establishes small costs: tiny-hit CPU +3.740% with every
paired command slower, small-copy +1.479% with 58 of 63 slower, and small-early
+1.756% with 57 of 63 slower. Tiny-many has -0.711% CPU by ratio of medians,
but only 31 of 63 paired commands improve (32 are slower) and instructions
rise +1.850%.
There is no zero-cost claim and no further tuned branch is selected.

## Products and method

The [raw packet](literal-origin-sealing-2026-10-21.json.zst) preserves all four
ordinary campaigns separately: precursor seven-pair and 21-pair runs at source
`c4e94368b29ac01dc3bfc3b42fe3ef553be08d3f`, then revised 21-pair and
63-pair runs at `728cf9ce540fa960378db36dabdfe378217c0c9e`.
These different source baselines are never pooled. Source tags are
`perf/literal-seal-safe-owner-2026-10-21` and
`perf/literal-seal-single-node-2026-10-21`. Both retain erly
`5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`. The revised tree is
`4a20e35f81206d549846334afe4035b7ce9a474f`.

Ordinary products use Rust 1.95.0, release optimization, default System
allocation and no observation features or profile overrides. Baseline Term
features are empty; the candidate adds only `literal-origin-seal-index`.
Revised builds use `cargo test --release --locked -p dreamvm-term --lib
--no-run --message-format=json`, adding that private feature for the candidate.
Original precursor builds omit `--locked`; exact commands remain in their
separate freeze manifests. The actual Cargo artifact and complete feature
closures qualify each freeze.
Revised ordinary executable SHA-256 identities are:

- Baseline: `ac6eb2cdfe91e8f1acd69c8e3c6c67bc80d811c94c9150ed3925199514263068`
- Candidate: `05a7f7d9b667f05ef1eabb2b7ee2102f85bcf7295b31c8f9be2396eb24c4caab`

The packet includes per-file SHA-256 and text for scripts, launches, host
observations, A/A and A/B phases, per-cell commands/stdout/stderr/exits, Cargo
JSON, freeze metadata and correctness smokes. It retains the failed strict
lint receipt and the redundant-drop cleanup's passing lint separately. Frozen
ELFs remain identified by manifests and are omitted from the packet. Original
and revised allocation observations remain separate from ordinary timings.

`scripts/perf-fixed-compare.py` runs equal-work A/A and interleaved A/B phases
pinned to CPU 8 on AMD RYZEN AI MAX+ 395. Child CPU is wait4 user plus system
time over the complete command, including fixture construction, installation,
checks and retirement. User-mode instructions and cycles include the wrapper.
Peak RSS is whole-command child peak, not VM-owned bytes. Exact input and
completed-work digest checks qualify each run; these checks do not establish
a separate OTP equivalence proof. Graph and origin counts vary independently;
shared tuple edges remain aliases, with none/early/late/duplicate and copy
controls. No samples or negative cells are excluded.

The revised 63-pair host series contains 199 samples, load 0.93 to 2.41 and
CPU 8 frequency 1.846 to 4.989 GHz under powersave. Source-only agent work
continues during timing, with no builds or tests. These observations qualify
the timing window without claiming an idle host. All 63 large-none and
large-late pairs improve both CPU and instructions. No post-rebase timing is
substituted for the frozen source results.

## Revised confirmation

The table reports candidate versus baseline ratios of medians from the
63-pair confirmation. CPU and cycles depend on observed host conditions;
A/A and all individual records remain in the packet.

| Case | Child CPU | Instructions | Cycles |
| --- | --- | --- | --- |
| large-late | -80.668% | -73.840% | -72.332% |
| large-none | -80.900% | -73.897% | -72.493% |
| large-one-origin | -0.345% | -0.666% | -0.307% |
| literal-only | +0.245% | -0.052% | -0.004% |
| literal-only-copy | +0.034% | -0.095% | -0.054% |
| more-nodes | -3.732% | -4.978% | -2.527% |
| more-origins | -12.131% | +10.221% | -6.371% |
| no-origins | +0.748% | -0.358% | +0.352% |
| small-copy | +1.479% | -0.127% | +1.228% |
| small-duplicate | +1.766% | +1.455% | +1.054% |
| small-early | +1.756% | +1.354% | +1.139% |
| small-late | +0.579% | +0.946% | +0.306% |
| small-none | -0.015% | +1.443% | +0.051% |
| tiny-hit | +3.740% | +1.395% | +1.822% |
| tiny-many-origins | -0.711% | +1.850% | -0.060% |
| tiny-unrelated | -1.198% | +0.200% | -0.745% |

## Allocation-only observations and controls

The revised diagnostic products use the test profile (opt-level 1 with debug
assertions), `collection-lease-observation`, `test-observability` and allocator
`count-allocations`. They supply no CPU evidence. Their separate frozen
manifests assert this profile and exact feature closure. Every diagnostic
command uses one repetition; all 24 digest/allocation controls pass.

| Input | Baseline allocations | Selected allocations | Selection capacity bytes |
| --- | --- | --- | --- |
| Empty immediate | 2 | 2 | 0 |
| Literal only | 19 | 19 | 0 |
| One runtime node, 17 or 1,024 unrelated origins | 18 | 18 | 0 |
| One runtime node and selected literal | 21 | 22 | 32 |
| Eight runtime nodes, unrelated origins | 34 | 35 | 128 |
| Eight runtime nodes, late or duplicate selected literal | 40 | 41 | 144 |
| Eight runtime nodes, copy literals | 59 | 59 | 0 |
| 1,024 runtime nodes and late selected literal | 1,098 | 1,099 | 16,400 |

Capacity bytes describe only the temporary selection vector, not the total
planner peak or heap footprint. Indexed traces add one allocation and scratch;
single-actual-node and copy controls add neither. Whole-command RSS remains
available in the ordinary raw results without a selected memory-saving claim.

Before production selection, the focused first-match VM rejection,
selection-refusal/skip and fixed-work controls pass, including both one-node
and indexed traces. Strict candidate Term lib/tests clippy passes after removal
of an unnecessary explicit drop in the private test. All eighteen ordinary
release correctness smokes pass. At production selection source
`fd55cc37ce`, 993 default Term libtests pass with six skipped; strict default
Term lib/tests clippy, formatting and diff checks pass. The packet retains
that source identity, exact argument vectors, raw logs and exit receipts.
The frozen campaign remains immutable. Documentation effect is
maintainer-only: the private sealing algorithm and evidence change, with no
public API or BEAM behavior change.
