# C1/C3 recovery spike: retained measurements and limits

Documentation effect: maintainer evidence. These are prototype results, not
integrated production qualification or proof that the recovery goal is met.

## Comparison boundary

The historical product is DREAM `1461a5bf5` paired with erly `9fdd1a60d`.
Reconstructed sources and the saved default and interpreter executables are
under `/home/devuser/dream-main-disk/tmp/c1-post-closeout-perf/before/` and its
parent. The provenance record is
`/home/devuser/dream-main-disk/tmp/c1-c3-broader-perf-2026-10-11/identity.txt`.
The current spike branch is `work/c1-c3-perf-fix-spike`.

The complete matched recovery basket below uses the frozen ordinary release
at `f27dc9532`, before the subsequent metadata and entry-adapter changes.
One serialized CPU-2 round executes the retained inputs through current,
historical default, and historical interpreter binaries. Every command
finishes successfully and complete stdout agrees. These whole-command CPU
times include startup. The basket is a subset of the release obligations;
it does not replace full-size rows or unmeasured socket, application, timer,
distribution, and scaling work.

| Workload | Spike CPU s | Old default CPU s | Old interpreter CPU s | Spike / old default |
| --- | ---: | ---: | ---: | ---: |
| External calls, 5M | 0.18176 | 0.04214 | 1.48376 | 4.31 |
| Identity append, 5M | 0.23081 | 0.02750 | 0.67132 | 8.39 |
| Counters, 4 x 500K | 0.22800 | 0.11540 | 0.53538 | 1.98 |
| ETF, 500 | 2.75794 | 0.71607 | 0.71539 | 3.85 |
| Parser, retained 20-pass input | 1.49676 | 0.22340 | 0.47958 | 6.70 |
| Ring, 1000 x 750K | 4.60499 | 0.88571 | 0.79280 | 5.20 |
| Gen_server, 300K | 21.25814 | 2.92724 | 2.97814 | 7.26 |
| Fib 37 | 0.33538 | 0.13363 | 7.50116 | 2.51 |
| Full counters, 4 x 3M | 0.98076 | 0.61677 | 3.15457 | 1.59 |
| Published ring, 1000 x 100K | 0.75919 | 0.13130 | 0.12446 | 5.78 |
| Published gen_server, 10K | 0.78683 | 0.12470 | 0.12315 | 6.31 |
| Published fib 35 | 0.17251 | 0.06313 | 2.76186 | 2.73 |

All rows still miss the old product. The old interpreter controls establish
that messaging, ETF, and parser losses cannot all be attributed to lost JIT
coverage. The historical product also changes allocator and other components;
this table does not isolate one architectural change.

Raw configuration, result JSON, stdout, counters, and frozen executables live
under `/home/devuser/dreamvm-secondary-audit/`. The basket's compact source
record is `alias-and-counter-final-original-metrics.json`; detailed command
records are under `results/alias-and-counter-final-original-basket/`.

The repository retains the [comparison JSON](c1-c3-recovery-spike-2026-10-14.json)
and [exact input configuration](c1-c3-recovery-spike-2026-10-14-config.json).

## Decisive local effects

- Reusing the original prepared `ok` atom owner cuts the matched same-erl
  four-scheduler full-counter CPU from 4.241695 to 1.588575 seconds and wall
  time from 1.467577 to 0.815817 seconds. Instructions fall only 0.150 percent.
  Sampled atom clone/drop read-modify-write traffic and this result support
  shared ownership contention as a major cause. This launcher boundary is
  separate from the direct CLI counter rows above. Old S4 CPU is 0.888735
  seconds, so the local win does not establish parity.
- Removing alias transfer wrappers and folding the existing payload roots
  directly produce useful gen_server gains. The retained complete row still
  takes about 21.26 seconds versus 2.93 historically. Its sampled collection
  share is about 2.7 percent; collection cannot explain the whole loss.
- BIF metadata inlining at `b3544f701` improves paired append CPU by 13.69
  percent and instructions by 5.228 percent. Other rows have mixed CPU effects.
- Native invocation adapter reuse at `5c11a0ff2` improves paired external-call
  CPU by 16.93 percent and instructions by 5.359 percent. Full-counter CPU
  rises 2.988 percent despite fewer instructions. Messaging and compiler
  physical work are essentially unchanged. These pairs do not refresh the
  complete historical basket or justify multiplying percentage gains.

The final adapter's compiler control is about 28.27 CPU seconds for rebuild
and 2.53 for no-op. An earlier controlled historical screen records 3.821 and
0.528 seconds. It is not a new interleaved historical comparison. Artifact-set
and no-op preservation checks pass; DREAM and OTP BEAM hashes differ, so this
is not byte-identical compiler-output proof.

Focused runtime laws and edge probes support the retained prototypes. Full
lifecycle, migration, trace, reload, fairness, and release qualification remain
production work. One external native mechanism law records zero calls on both
its exact parent and candidate; that inherited red is not passing mechanism
qualification.

## Heap and construction diagnostics

Current minor collection builds a replacement coallocation and recopies old
storage. Historical minor collection promotes young survivors into the
existing old region. Both promote all young survivors; that rule is not new.

The decode diagnostic counts 237 minor collections, 21,819,424 old words
recopied, 8,809,136 young words moved, and 30,321,920 vacant destination words
initialized. The roundtrip diagnostic counts 124 minors, 16,801,391 old words
recopied, and 5,158,720 young words moved. These describe work in those
instrumented inputs, not an isolated speedup opportunity.

Forcing fullsweep-after-zero improves current diagnostic decode CPU by about
22 percent while the old control stays near flat. It changes policy, liveness,
collection counts, and observable metadata. It is not a retained recovery fix.
Preserving old storage within B5 has not been prototyped; separate allocation
is a candidate, not a proven necessity.

A temporary construction census at `5c11a0ff2` observes 607 moving generated
builds covering 10.759M existing direct words for 35,938 new plan nodes, and
1,467 moving Fragment installations covering 19.353M existing direct words for
500,891 new objects in compiler rebuild. There is substantial unused young
capacity across these attempts. Cold-slot, typed-record-byte, unsupported
shape, and direct-capacity misses need separate attribution.

Those counts overlap other work and cover only named moving paths. They are
not CPU shares or proof that each attempted word is physically copied. The
diagnostic source and executable are isolated from the ordinary release.
Do not add these volumes to collector volumes or treat census timing as a
performance result.

## Interpretation limits

A current external-loop profile puts much of its self sampling in
`RegionSetOwner::with_owner_term_read_loan`, which contains the inlined native
bridge. That symbol is not evidence that acquiring a heap loan consumes the
same share. Scratch snapshots and reentry machinery are concrete source work;
profile skid and inline attribution limit any predicted gain.

Older catastrophic ratios, component tournament results, and profiles of
already removed code remain useful historical evidence. They are not current
tip measurements. Follow the [recovery lessons](../c1-c3-recovery-lessons.md)
and [runtime delivery plan](../../plans/runtime-architecture-ceiling-removal.md)
for the resulting design questions.
