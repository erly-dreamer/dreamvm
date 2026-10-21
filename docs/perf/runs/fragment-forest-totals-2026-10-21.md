# Receiver forest retained schedule totals

Retain checked immutable Fragment schedule report totals in the existing
semantic workspace. The independent-backing 1,024-role consumer reduces child
CPU by 14.797%, instructions by 14.467% and cycles by 11.629% in the extended
comparison. Shared-backing short controls remain noisy and do not establish
blanket noninferiority. The private workspace grows from 1,056 to 1,072 bytes.
This accepts one local accounting change, not whole-runtime recovery or S5
closure.

## Frozen products and method

Measurements use source `65c0698549e0022b3af17000c961e4a9ea26749f`, preserved
by local tag `perf/fragment-forest-safe-owner-2026-10-21`, and source tree
`c13c2d33ec58c2e8be87cc02000ae7dbe0aaf79d`. Erly is
`5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`. Rust and Cargo are 1.95.0,
LLVM is 22.1.2, and the host target is x86_64-unknown-linux-gnu. Both use the
System allocator, ordinary release opt-level 3, no debug assertions or
overflow checks, and no RUSTFLAGS, compiler wrappers or allocation observer.
Cargo.lock SHA-256 is
`7a1ec44cca3ad99a141309d15c9270436753e12e993cfa693f5bf61f5a4e56d2`.

| Product | ELF SHA-256 |
| --- | --- |
| Baseline | `06d9a50e1b75938f37a64f0def770e630b974b9d680544417b6924f1fc9f02d7` |
| Candidate | `6c41c9235ccc0680643d6b38c9f6c42688d27b8697f7c3092321a90c03031a73` |

Cargo selects the actual Term libtest from
`cargo test --release --locked -p dreamvm-term --lib --no-run --message-format=json`.
The candidate adds only `--features fragment-forest-totals`; the baseline has
no Term features. Product manifests retain the complete artifact feature
closure and verify the default allocator artifact. The frozen binaries and
manifests are read-only; pre/post hashes agree for each cell. Measurements
precede production selector deletion and rebase and do not measure that final
source.

The direct executable runs the ignored exact test
`execution_word::persistent_map_store::tests::fragment_forest_totals_fixed_work`
with `--ignored --exact --nocapture --test-threads=1`. The bounded owning-crate
consumer prepares actual receiver forests of equal two-pair Fragment maps,
then hashes and compares their first/last roots twice through semantic kernels.
Independent roots have distinct backing; shared roots clone one backing.
Preparation, construction, semantic operations and teardown are all measured.
It checks exact binding counts, independent known-fixture hashes, repetition
digests, budget peak/live ordering and final backing-owner retirement.

The [raw text artifact](fragment-forest-totals-2026-10-21.json.zst) preserves
initial and extended plans, all samples and raw perf subprocess records,
commands, exits, stdout/stderr, guards, pre/post product hashes, Cargo output,
product manifests, smoke records, frozen consumer/implementation sources and
runner sources. ELF files are omitted. Archive SHA-256 is
`664e5646e20f9d4e7eb5159316f105811d68f61e0c5f6ed793c9f32fbd0ee133`.
The JSON `files` map contains original text under campaign, products,
freeze-logs and frozen-source paths. No samples are excluded.

`scripts/perf-fixed-compare.py` drives direct Rust libtests without a measured
Python workload adapter. CPU is wait4 child user plus system CPU for the
whole Rust command. Instructions/cycles are user-mode perf counters and include
the Python wait4 supervisor; separate perf task-clock and peak RSS remain in
the artifact. Each initial cell has seven interleaved A/A and A/B pairs; the
extended campaign repeats every cell with 21 pairs, retaining initial results.
The campaigns remain separate: neither pooling nor favorable sample selection
produces the reported medians.
Environment variables `DREAM_FOREST_ROLES`, `DREAM_FOREST_SHARED` and
`DREAM_FOREST_REPETITIONS` select the table inputs. Repetition digests are
15607463150113129652 (1,000), 9299781078226956658 (100) and
2036096077224191357 (10), shared by both products and backing modes.

The AMD RYZEN AI MAX+ 395 host pins measured work to CPU 8, with sibling 24.
Root serializes measurement against builds and other timing; source work may
continue. Extended host observations retain powersave governors throughout.
The one-second observations are preserved at
`campaign/extended-21/host-observations.jsonl`; load averages range from 0.46
to 1.14. Per-record procstat also retains sibling 24 observations.
CPU 8 reported frequencies range from 1,985,172 to 4,992,182 kHz; sibling 24
reports 2,000,000 kHz. Endpoint activity over that observation series is 4.027%
whole host, 87.381% CPU 8 (including measured work), and 0% sibling 24.
Frequency is observed, not locked. Per-command process/load snapshots remain
in both campaigns; the extended observer is sampled, not continuous proof of
host inactivity.

## Fixed-work results

Changes below compare A/B medians; CPU includes the complete command.
Independent/shared describe backing identity, not different semantic values.

| Roles/backing | Repetitions | Initial CPU | Extended CPU | Extended instructions | Extended cycles | Extended A/A CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 independent | 1000 | +5.838% | -1.762% | +0.011% | -0.882% | -7.252% |
| 1 shared | 1000 | -0.731% | -1.021% | +0.020% | -0.811% | -0.041% |
| 3 independent | 1000 | -0.684% | -0.446% | +0.018% | +0.256% | +0.071% |
| 3 shared | 1000 | +0.291% | -0.475% | +0.005% | -0.282% | -0.120% |
| 32 independent | 100 | +0.146% | -1.253% | -0.347% | -0.546% | +0.098% |
| 32 shared | 100 | +4.915% | +3.133% | -0.025% | -0.020% | -0.275% |
| 1024 independent | 10 | -14.518% | -14.797% | -14.467% | -11.629% | -0.707% |
| 1024 shared | 10 | +4.569% | +1.516% | +0.035% | +0.029% | +0.554% |

Every extended independent 1,024-role CPU pair favors the candidate. Its CPU
medians are 32.668 versus 27.834 ms; ranges are 32.386-33.288 versus
27.561-28.067 ms. This agrees with the initial direction and instruction
reduction. Shared 32/1,024-role controls have baseline CPU medians near
1.85/1.91 ms. Their positive CPU ratios and almost unchanged instructions
remain limitations. Each shared control has positive paired CPU deltas in
11 of 21 pairs, rather than consistent per-pair regression. These short
commands do not justify a blanket regression
or noninferiority conclusion. The one-role A/A outlier also warns against
interpreting small CPU changes as the accounting mechanism.

## Resource and ownership decision

Two checked u64 totals add 16 inline bytes to every semantic workspace, with
no new collection, heap allocation by this mechanism, or retained owner.
No allocation-call count was measured for this comparison. Report sums cover immutable
schedule payload/allocation reports; vector/table capacities are still observed
at each accounting boundary. Existing semantic work and budget charges remain
unchanged. RSS is whole-process peak evidence and does not measure that inline
cost or establish allocator savings.

Append computes checked totals before publication. Clear and final transfer
reset totals with schedule custody. Prune computes the surviving reports before
replacing the schedule container. Focused controls compare cached totals with
an independent fold and cover shared/distinct operations, overflow refusal,
prune, budget refusal and owner retirement. The frozen source had independent
source review before measurement. Final integrated validation belongs to the
production source after selector deletion.

Delete the experimental feature and retired folding branch; keep the focused
controls and bounded fixed-work consumer. Documentation effect is maintainer
only: public values, errors and API contracts do not change. This resolves the
receiver-forest repeated accounting finding only. Other preparation costs,
whole-runtime performance, original benchmark recovery and S5 acceptance
remain open.
