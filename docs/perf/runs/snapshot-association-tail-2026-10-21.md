# Checked inline snapshot Association tail selection

Select the checked young-tail append for inline tuple-plus-cons Associations.
The final matched ordinary comparison uses 38.345% to 89.827% less whole-child
CPU on eligible native Store-backed commands. The confirmed compound/33 merge
fallback control costs +0.463% CPU. Accept that small cost for the large
eligible-command gains and one checked writer, without adding an index,
scratch structure or heap owner. This is a complete consumer comparison,
not whole-VM recovery or a claim about map-producer frequencies.

## Consumer and selected boundary

The selected path appends five words only when both resolved Association fields
are inline and the checked young tail has capacity. It retains the existing
complete-root transaction, writer, source checkpoint, direction, logical bill
and fallback on capacity, noninline inputs or selected fault points. Publication
commits the tuple-plus-cons extent last. This does not select a second heap
owner, snapshot reader or result order.

The measured native producer executes a real BEAM publisher, looks up the
result through the runtime persistent-term table, and delivers that original
owned value through typed native ingress to a real receiving BEAM process.
That route can retain Store-backed source entries. Ordinary BEAM imports
normalize the source to resident overlays, so the native result cannot be
attributed to every map producer. Native compound controls and ordinary inputs
remain separate cases.

Each command includes scheduler and module setup, source production, send and
receive, all requested operation rounds, repeated complete expected-payload
and order validation, retained receiver heap checks, result export, owner
retirement and scheduler teardown. It does not isolate the Association writer
or predict whole-VM performance. The fixture checks full results, not only the
printed work digest.

## Final frozen products and method

The production base is `717fa126e84dc1cda2839ac774eea97a0a341522`.
The final products use identical updated consumer and fixture contents across
the same eight files. Both have an empty Term feature set and the same scheduler
features: `beam`, `default`, `native-processes` and
`snapshot-association-consumer`. Actual Term and scheduler library profiles
are Rust 1.95.0 release opt-level 3, `test=false`, without debug assertions, overflow
checks, observation or allocation-counting features. Erly is
`5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`.

| Product | Source | ELF SHA-256 |
| --- | --- | --- |
| Final baseline | `852acbcb87999a96711e30d7abbe1ffb376d71e2` | `5c59898c6a98356bbdaef5562c31aeb0a7154a2f188f68b045fbe21ddabda14e` |
| Final selected | `6af7eb7df4730a27bda7f9953aab02b59fdf5f69` | `0dac636e39ba884018e0731f0afd90cdc626916b50c78870e6429ff1b2438ff3` |

The allocator is observed Jemalloc under the scheduler's actual Processes
accounting context. Certification qualifies provider eligibility; it does
not measure allocation calls, allocated bytes or peak memory. All thirty-two
smoke commands pass with identical stdout.

The final campaign runs thirty-two fixed cases, each with seven A/A and seven
interleaved A/B pairs, pinned to CPU 8 on the AMD RYZEN AI MAX+ 395. Sibling 24
and the host remain monitored, with the powersave governor. It reuses the
initial campaign's frozen round counts without new calibration, and each final
command records that operand origin explicitly. The initial baseline-only
geometric calibration increases rounds from 1 through 16,384 until child CPU
reaches 150 ms. Both final products use identical fixed work.

The selected `task-clock` field is wait4 ELF-child user plus system CPU,
including all setup and retirement above. `perf-task-clock` is retained
separately. Hardware instructions and cycles inherit the Python wait4 wrapper
and its ELF child; they are not pure ELF or kernel counters. A/A variation is
reported rather than subtracted from A/B.

## Final measured cost

Twenty-four native inline cases combine 33, 256 and 1,024 entries with
`to_list`, `next`, `merge` and `keys_values`, each with 0 or 4,096 retained
receiver list elements. Their final CPU changes range from -38.345% to
-89.827%. Illustrative complete-command rows are:

| Case | Instructions | Cycles | Child CPU |
| --- | ---: | ---: | ---: |
| Native inline/33, merge, retained 0 | -80.861% | -67.302% | -68.226% |
| Native inline/256, merge, retained 4,096 | -87.934% | -75.963% | -77.651% |
| Native inline/1,024, next, retained 4,096 | -68.392% | -45.553% | -46.695% |

The four small ordinary Word-output controls, `keys_values` on 3 and 32 entries
with both retained sizes, use 0.526% to 0.964% less CPU. The ordinary
1,024-entry `next` control uses 0.285% less CPU; native compound/1,024 `to_list`
uses 0.256% less CPU. These small seven-pair changes do not establish blanket
noninferiority.

Two controls receive twenty-one further A/A and A/B pairs:

| Extended case | CPU ratio of medians | A/A CPU | Paired median CPU | Paired 95% interval |
| --- | ---: | ---: | ---: | ---: |
| Native compound/33, merge, retained 0 | +0.463% | -0.042% | +0.428% | +0.350% to +0.823% |
| Ordinary inline/33, merge, retained 4,096 | -0.324% | +0.003% | -0.426% | -0.541% to -0.180% |

The compound fallback control has a real repeatable cost: twenty of twenty-one
pairs use more selected CPU. That cost is accepted explicitly. Paired intervals
describe the median per-pair percentage change, not the ratio of medians. They
use 5,000 bootstrap resamples, seed 20261021, and zero-based sorted order
statistics 125 and 4874. Individual samples and every initial case remain in
the packet, including controls that do not improve.

The earlier comparison uses baseline
`16859fa8e0d111e615822b8ca5f4a5a7785f9b16` and feature-selected candidate
`bc2b8901b4956d013af90e38d94a83a471148045` over production `e72f35a7a5`.
Its thirty-two initial rows and three extended controls remain separate in
the packet. That precursor shows large eligible-command improvements and a
+0.202% ordinary/33 merge cost, but it neither replaces the final result nor
contributes pooled samples to it. Historical source-eligibility diagnostics
are explicitly untimed and are not product comparisons.

## Qualification and resource limits

The selected source is `6af7eb7df4730a27bda7f9953aab02b59fdf5f69` on
production base `717fa126e84dc1cda2839ac774eea97a0a341522`. Focused
qualification passes two scheduler resource tests and four Term tests, strict
Term and scheduler Clippy in observation and ordinary bench compositions,
and independent source reviews. These checks do not constitute integrated
workspace preflight acceptance.

The separate diagnostic proof observes actual successful appends on the
host-persistent source. Each receiver retains either 0 or 4,096 list elements;
the original map remains Store-backed with no overlay at the recorded stages.
The complete observed fractions are successes over output population:

| Entries | Retained cells | First to_list | Repeated to_list | next | keys_values | merge |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 33 | 0 | 32/33 | 33/33 | 33/33 | 66/66 | 64/66 |
| 33 | 4,096 | 33/33 | 33/33 | 33/33 | 66/66 | 65/66 |
| 256 | 0 | 254/256 | 255/256 | 256/256 | 512/512 | 511/512 |
| 256 | 4,096 | 256/256 | 256/256 | 256/256 | 512/512 | 511/512 |
| 1,024 | 0 | 1022/1024 | 1024/1024 | 1024/1024 | 2048/2048 | 2047/2048 |
| 1,024 | 4,096 | 1023/1024 | 1024/1024 | 1024/1024 | 2048/2048 | 2047/2048 |

Receive records zero appends before these operations. Counts qualify successful
use of the selected path, not allocation calls, allocated bytes or peak memory.
An N or 2N population does not make the fraction a pure capacity-hit ratio:
source eligibility, overlay entries introduced by consumers and capacity misses
all affect which operations reach the append path.

The [raw packet](snapshot-association-tail-2026-10-21.json.zst) preserves
initial and final products separately: exact commands, full Cargo artifact
profiles, ELF hashes, smoke output, every sample, host series, append-count
logs and qualification records. It contains binary-safe base and candidate
file snapshots, actual `.beam` bytes, source patches and both sides' identical
consumer overlays, so source survives deletion of experiment branches.
Executable payloads and build caches are excluded. The packet does not invent
allocation, bucket-byte or total-peak measurements.

This selects a private complete-consumer tradeoff. No allocated-byte,
allocation-call, peak-memory or total-runtime speedup claim is established.
Focused qualification does not replace integrated workspace acceptance.
Documentation effect is maintainer-only; no public API or observable BEAM
behavior change is intended.
