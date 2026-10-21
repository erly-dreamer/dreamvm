# Retained map-key census stamps

## Decision

Select lazy builder-owned visit marks with monotonic key stamps for synchronous
and incremental decoded canonical maps. Reuse initialized marks across sibling
maps, retaining the original logical work receipts. Keyless maps skip marks and
traversal-stack allocation after unchanged budget preflight. Delete the temporary
algorithm selector and both original baseline kernels.

The final observed Jemalloc host-thread consumer uses 42.915% to 45.975% less
scheduled task CPU for the measured 1,024 sibling-map constructions. Accept its
singleton costs of +2.347% synchronous and +4.562% decoded CPU. System-backed
synchronous 32-map, deep-key and shared-key commands cost +5.282% to +6.751%
CPU. These costs, larger retained mark capacities, and larger builder types are
explicit tradeoffs for repeated-map construction. There is no input-frequency,
blanket noninferiority, whole-runtime recovery or total peak-memory claim.

## Frozen products and workload

The rejected touched-index precursor is `30811b7c1f`; monotonic stamps are
`0de713fc07`. The observed Jemalloc pair uses `84cca4b263`. Final production
source `8e703d4ff5` removes the selector and adds the generic keyless bypass.
All use erly `5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`.

The direct `map-census-consumer` bench calls one shared owning helper in the
normal Term library. Build with `cargo build --release -p dreamvm-term --bench
map_census --features map-census-consumer`, adding `jemalloc-provider` for that
allocator. Historical experiment candidates additionally enable the now-deleted
`map-census-scratch` feature. The normal library is opt-level 3 with
`test=false`, no debug assertions or overflow checks; the bench target is only
the entry point. No timing product enables counting or test-observability.

Jemalloc uses the selected CLI allocator wrapper. Global observation precedes
origin creation; one certified Processes context spans construction and
retirement. This qualifies cacheless host-thread preparation, without scheduler
thread caches or a full CLI workload. System products use the implicit allocator
without that observation. These are distinct compositions, not interchangeable
measurements.

| Product | Executable SHA256 |
| --- | --- |
| Jemalloc baseline | `9e6676b422b4f5c6936c81826cb758d7e08f6d981f8ae29235d5839872907707` |
| Jemalloc final | `ea7260b2b738af1cfb52bb6d6833b590ea4d8b7f87d7559d80c4a7b660537259` |
| System baseline | `a3739436b97e24a2715b44e22f49995f882a7a50adf279173afbd9a9e37b4484` |
| System final | `51dde0a63765600d8539622b1676d5a89c9aa8e3886627d0f762274e6315ccee` |

Sibling cases construct separate singleton maps. Deep keys add 16 nested tuple
levels; shared keys reuse that graph. Empty cases construct keyless maps;
nonmap controls construct tuples, and zero controls construct an empty root.
Each command validates the completed shape, key/value contents, depth and
applicable aliases. Decoded work digests must also match the original complete
logical receipt. Transfer uses 32 deep-key maps with one-unit slices and moves
the actual partial owner between advances. Exact environments and repetitions
are retained per command in the raw packet.

The host is an AMD RYZEN AI MAX+ 395, powersave governor, CPU 0 with SMT sibling
16. Builds, tests and formatters are held during measurement. The existing
`scripts/perf-fixed-compare.py` warms both frozen products, records A/A, then
alternates A/B order. User instructions and cycles accompany scheduled
`perf task-clock:u` for the complete command, including startup and teardown.
No wait4 observation wrapper runs in these timing campaigns.

## Final results

Percentages are ratios of medians; lower is better. Every row uses the final
production binary, not the experiment selector. Raw samples retain matching
payload/work digests, CPU snapshots and host process observations.

### Observed Jemalloc host thread

| Case | Pairs | Task CPU | Instructions | Cycles | A/A CPU |
| --- | ---: | ---: | ---: | ---: | ---: |
| decoded-deep | 7 | -42.137% | -51.663% | -42.216% | -0.536% |
| decoded-empty | 7 | -50.417% | -71.196% | -50.449% | -2.156% |
| decoded-empty-single | 21 | -4.249% | -0.518% | -4.397% | -0.939% |
| decoded-nonmap | 7 | -1.642% | -0.212% | -1.698% | +1.082% |
| decoded-sibling-1024 | 7 | -42.915% | -58.929% | -42.993% | -1.581% |
| decoded-single | 21 | +4.562% | +5.821% | +4.478% | +0.107% |
| decoded-transfer | 7 | -12.015% | +9.701% | -12.061% | +3.687% |
| decoded-zero | 21 | +0.826% | +1.942% | +0.797% | +0.354% |
| sync-deep | 21 | -15.470% | -7.240% | -15.518% | +0.053% |
| sync-empty | 7 | -75.310% | -77.787% | -75.509% | -0.997% |
| sync-empty-single | 21 | -23.842% | -22.406% | -23.962% | +0.223% |
| sync-nonmap | 7 | +0.092% | +0.347% | +0.122% | +0.293% |
| sync-shared | 21 | -14.428% | -6.233% | -14.578% | -0.166% |
| sync-sibling-1024 | 7 | -45.975% | -33.753% | -46.472% | -0.444% |
| sync-sibling-32 | 21 | -28.312% | -17.841% | -28.774% | -0.085% |
| sync-single | 21 | +2.347% | +4.064% | +2.621% | -0.322% |
| sync-zero | 21 | -5.734% | +1.659% | -5.803% | +0.212% |

### Implicit System

| Case | Pairs | Task CPU | Instructions | Cycles | A/A CPU |
| --- | ---: | ---: | ---: | ---: | ---: |
| decoded-sibling-1024 | 7 | -49.118% | -62.163% | -49.696% | +3.008% |
| sync-deep | 21 | +6.751% | -1.530% | -6.085% | +0.214% |
| sync-shared | 21 | +6.662% | -1.130% | -5.617% | +0.095% |
| sync-sibling-1024 | 7 | -37.252% | -31.685% | -41.064% | +0.665% |
| sync-sibling-32 | 21 | +5.282% | +3.407% | +5.363% | +0.106% |
| sync-single | 21 | +1.263% | +10.128% | +0.935% | +0.042% |

Singleton losses and System losses are supported by repeated paired samples,
not dismissed as host noise. Descriptive paired-median 95% bootstrap intervals
use 10,000 resamples with seed 904. Jemalloc singleton paired medians are
+2.216% [0.875%, 3.108%] and +4.490% [2.496%, 6.469%]. System 32-map,
deep and shared paired medians are +5.650% [4.945%, 6.242%],
+7.145% [6.572%, 7.340%] and +6.505% [6.334%, 6.910%]. All final
command-window SMT busy medians are zero; maxima reach 16.7% in short windows.
These discrete CPU snapshots do not prove every window was idle. The repeated
System deep/shared regressions also appear in the preceding 21-pair campaign.

The Jemalloc decoded nonmap and decoded zero intervals cross zero. The transfer
row has +3.687% A/A CPU variation and more instructions; it establishes no
general transfer speedup. No-map controls do not justify a runtime-wide claim.

## Rejected precursor and allocator diagnosis

Touched-index reset adds two more vectors and materially regresses small
System commands: 21-pair CPU medians of paired changes are +13.218% for one
synchronous map and +10.631% for 32 maps. It is rejected despite large-input
wins. Monotonic stamps remove those touched vectors; source history and the raw
packet retain both attempts without keeping another branch or runtime path.

In the pre-selection monotonic System deep-key diagnostic, seven interleaved
bare-child pairs independently show median user CPU falling from 0.293956 to
0.266709 seconds, while system CPU rises from 0.002003 to 0.047980 seconds.
Minor faults rise from 1,102 to 126,450; major faults remain zero. This explains
why lower user-mode cycles do not establish lower total scheduled CPU. The
separate resource split is diagnostic evidence, not a replacement timing metric.

## Storage and correctness

| Compiled type | Baseline bytes | Final bytes |
| --- | ---: | ---: |
| TermBuilder | 136 | 160 |
| Partial session transfer | 688 | 712 |
| Pending operation | 288 | 288 |

A keyed builder allocates a 96-byte scratch owner plus two growing mark vectors.
Final empty/nonmap/zero controls report no owner and zero mark capacity.
Marks remain live during sealing and are absent from the sealed plan.
These are targeted payload/capacity observations, not total transient peaks.

Separate instrumented `cfg(test)` diagnostics at `0de713fc07`, before the
keyless bypass and allocator observation, count allocation/reallocation calls.
Synchronous singleton calls increase 13 to 14; 1,024 siblings decrease 6,170 to
4,144; deep keys decrease 5,662 to 5,175. Decoded siblings decrease 7,203 to
5,177. Nonmap calls are unchanged. Singleton mark capacity increases 16 to
32 bytes, siblings 32,752 to 40,960, and deep keys 73,712 to 131,072, plus
the separate scratch owner. These diagnostic figures qualify that precursor's
keyed algorithm; they are not final Jemalloc allocation counts. The final
keyless bypass removes the precursor's unnecessary empty-map marks.

Fresh Luna and Sol reviews cover monotonic range burning on refusal,
reset-before-growth on checked stamp exhaustion, partial-transfer custody,
logical receipts and selector deletion. Controls cover overlapping/shared key
graphs, refusal and retry, bounded rollover progress and keyless allocation
fault preservation. Both final products pass every fixed correctness smoke.
Integrated source `4309454ee5` joins the reviewed global-empty-tuple lifetime
correction and passes 1,034 Term library tests with seven skipped, plus strict
Term all-targets Clippy with the consumer and Jemalloc features. Its exact
commands, raw logs and results accompany the packet. This is focused validation,
not a fresh workspace nextest or full preflight claim.

The [compressed evidence](map-census-stamps-2026-10-21.json.zst) retains rejected
and selected campaigns, final confirmations, profiles, hashes, resource-only
diagnostics and integration validation. Replay a row with the existing runner,
the corresponding frozen products and the environment recorded in that row.
The packet is 673,606 bytes; its SHA256 is
`b7abe563e9f5c4555f2ae891ea4b921ddf800f81690b6213436ff9659d6e233e`.
