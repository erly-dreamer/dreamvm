# Bounded Fragment head memo selection

Select one invocation-local memo with a linear prefix through 64 entries and
one fallibly reserved PlanMap thereafter. The large independent-head commands
use 2.0% to 6.3% less child CPU than the conservative unbounded Vec control.
This accepts an asymptotic CPU tradeoff with larger scratch and real small-case
costs. The earlier all-Map candidate is rejected. These are owning Term release
libtests, not CLI products or whole-runtime recovery evidence.

## Boundary and decision

Both admission paths retain one source/binding-qualified memo and strong
original-edge custody. Promotion reserves the complete destination before
moving any entry; refusal preserves the linear prefix for retry. First
representatives, original head wrappers sharing an immutable Store kernel,
exact replacement ordinals, binding/locus/generation qualification and literal
reuse/pruning remain intact. The whole-region `with_owned` bridge restores the
complete original returned owner; this comparison does not measure that bridge
separately. No threshold sweep or second production authority is selected.

The all-Map candidate pays index costs on every invocation. Its confirmed
32-head flat command costs +4.492% CPU; the 1,024-binding command costs +4.550%
CPU and +11.486% whole-command peak RSS. The latter paired CPU median interval
is +4.205% to +4.989%. Retain that rejection; bounded results do not replace it.
The bounded form limits prefix search while avoiding promotion on small memo
cardinalities. Its readability and large-input work bound justify the measured
costs below, without a claim about real-program input frequencies.

## Frozen products and method

Ordinary products use default System allocation, Rust 1.95.0, release opt-level
3, no debug assertions or overflow checks, no RUSTFLAGS and two build jobs.
The baseline has no direct Term feature; the candidate adds only the private
`fragment-head-memo-index` test selection. Neither enables test observation or
allocation counting. Both compare conservative prequalified Store/binding keys;
the Vec control already omits former repeated binding projection, so these
numbers cannot attribute a gain to that omission.

Cargo selects the actual Term libtest artifact from:

```sh
cargo test --release -p dreamvm-term --lib --no-run --message-format=json
cargo test --release -p dreamvm-term --lib --no-run --message-format=json \
  --features fragment-head-memo-index
```

| Comparison | Frozen source and tag |
| --- | --- |
| Rejected all-Map | `0faa07f8617ded7d6a6a75b40fd5223264395214`, `perf/head-memo-map-2026-10-21` |
| Selected bounded | `9aebf620e5094c2eff745d6aefebf25c30a1a537`, `perf/head-memo-bounded-2026-10-21` |
| Earlier all-Map resources | `4678789ac830c636b91b823f4009dbad9c961cb8`, `perf/head-memo-resources-2026-10-21` |
| Bounded resources | `b4cd45ca45627537210e5c5c2cf6bdbd88506c6e`, `perf/head-memo-bounded-resources-2026-10-21` |

All products retain erly `5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`.
Exact trees, lock hashes, Cargo feature closures, build commands and frozen
executable identities are in the manifests and raw packet. Ordinary hashes:

| Form | Baseline SHA-256 | Candidate SHA-256 |
| --- | --- | --- |
| All-Map | `40066ca5d070543bffe73581e2ef040cf7a55c4c94ddb644d40ff9dce55b594f` | `b01da001413db0cc436ca60a3fc59661d436af32bc1fd553179ba37393261c47` |
| Bounded | `a70ebb8ca2131af863bd746d48d35088148d27a553264838fa5313dccb8b4a54` | `1c80f9bddb7085dccfb8c9410d0c8ec5d3a1920ab5207174fcea6b589f70047c` |

The [raw packet](fragment-head-memo-2026-10-21.json.zst) keeps every original
comparison phase, command, wrapper, smoke and parameter check, host series,
quiet-window record, frozen manifest, actual Cargo JSON and qualification log,
with per-file SHA-256 hashes. It separately retains both resource campaigns and
their stdout/stderr/exits. Source snapshots are also retained in the named Git
tags. Binaries are identified by hash and omitted from the compressed packet.
Measurements precede the rebase and deletion of experimental source.

The AMD RYZEN AI MAX+ 395 host uses CPU 8, SMT sibling 24 and powersave.
The bounded window starts at 2026-10-21 02:41 UTC with compiler process group
4154444 stopped at a compiler-only boundary; its Cargo, nextest and rustc
processes are present in stopped state. Agent source work continues. The
retained host series observes the window throughout; it is not evidence that
there is no other host activity. No additional timing is taken for selection.

`scripts/perf-fixed-compare.py` runs seven A/A and seven interleaved A/B pairs
for every bounded case. Twelve cases receive a separate 21 A/A and 21 A/B
confirmation at exactly the frozen work. The initial phases remain in the
packet. The table uses confirmation where present, otherwise the initial run;
no samples or negative cases are excluded. CPU is wait4 child user plus system
time, including fixture construction, installation, checks and retirement.
User-mode instructions/cycles include the Python wrapper. Peak RSS is the
whole-command child peak. Wrappers require the exact arguments, a passing test
and digest `77 * repetitions * (heads + bindings)`; matching digests establish
completion, not a separate OTP equivalence proof.

## Bounded fixed-work results

All entries are percent changes between product medians, without subtracting
A/A variation. Repetitions and all five workload parameters are frozen in the
packet. Shared cases reuse one head; independent nested cases include their
outer and child heads. Bindings qualify repeated immutable kernels under
separate persistent-source bindings.

| Case | Pairs | CPU | Instructions | Cycles | Peak RSS | A/A CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| h1-flat | 21 | +0.040% | +0.334% | +0.157% | +0.000% | +0.025% |
| h1-shared-flat | 21 | +0.107% | +0.348% | +0.067% | +0.000% | +0.111% |
| h1-nested | 21 | +0.810% | +0.270% | +0.670% | +0.000% | -0.072% |
| h1-shared-nested | 21 | +0.550% | +0.278% | +0.418% | -0.181% | -0.056% |
| h1-bindings | 21 | +0.108% | +0.390% | +0.095% | +0.467% | +0.039% |
| h32-flat | 21 | -0.120% | +0.147% | -0.226% | -0.566% | -0.071% |
| h32-shared-flat | 7 | +0.176% | +0.068% | -0.273% | +0.000% | -0.202% |
| h32-nested | 21 | -0.602% | +0.211% | -0.647% | +0.155% | +0.065% |
| h32-shared-nested | 7 | +0.112% | +0.111% | +0.031% | +0.775% | -0.225% |
| h32-bindings | 21 | -0.315% | +0.325% | -0.410% | +0.181% | -0.146% |
| h64-flat | 7 | -0.843% | +0.129% | -0.718% | +0.000% | -0.039% |
| h64-nested | 7 | -0.640% | +0.533% | -0.712% | +0.285% | +0.088% |
| h64-bindings | 21 | -0.149% | +0.729% | -0.012% | -0.181% | +0.116% |
| h65-flat | 21 | +0.346% | +1.412% | +0.437% | +0.000% | +0.082% |
| h65-nested | 7 | -0.271% | +0.589% | -0.049% | +0.000% | -0.094% |
| h65-bindings | 21 | -0.070% | +0.730% | -0.068% | +0.000% | +0.063% |
| h1024-flat | 7 | -3.366% | -1.888% | -3.370% | +0.000% | +0.194% |
| h1024-shared-flat | 7 | -0.028% | +0.003% | -0.032% | +0.414% | -0.119% |
| h1024-nested | 7 | -6.321% | -4.363% | -6.053% | +0.347% | -0.125% |
| h1024-shared-nested | 7 | -0.063% | +0.002% | +0.101% | -0.026% | -0.107% |
| h1024-bindings | 21 | -2.013% | -0.927% | -1.452% | -7.760% | -0.228% |

The 1,024 independent flat and nested cases improve CPU and instructions.
Their paired CPU median 95% bootstrap intervals are -3.825% to -2.740% and
-6.561% to -6.076%. The confirmed binding interval is -2.196% to -1.634%.
Bootstrap uses seed 20261021 and 5,000 resamples; these are paired-median
intervals, distinct from the ratio-of-medians CPU column above.

Costs remain: confirmed one-head nested and shared-nested CPU is +0.810% and
+0.550%, with paired intervals +0.186% to +0.859% and +0.134% to +0.865%.
At 65 flat heads, promotion costs +0.346% CPU and +1.412% instructions, with
paired CPU interval +0.115% to +0.794%. The initial 32-head shared-nested row
costs +0.112% CPU, with paired interval +0.012% to +0.377%. These observations
are retained as regressions, not dismissed through an average or input-mix
assumption. No average gain is reported. RSS variation does not establish a
memo-caused saving or regression for the selected implementation.

## Rejected all-Map results

The earlier command phases remain separate. This table uses its recorded
selected comparison for each case, including confirmation where taken.

| Case | Pairs | CPU | Instructions | Cycles | Peak RSS | A/A CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| h1-bindings | 7 | +0.462% | +0.438% | +0.317% | +0.000% | -0.391% |
| h1-flat | 21 | +1.677% | +0.845% | +1.744% | +0.000% | +0.049% |
| h1-nested | 21 | +1.040% | +0.972% | +1.081% | +0.000% | -0.001% |
| h1-shared-flat | 7 | +2.415% | +0.849% | +2.207% | +0.155% | +0.244% |
| h1-shared-nested | 7 | +0.966% | +0.995% | +0.889% | +0.623% | -0.267% |
| h1024-bindings | 21 | +4.550% | -0.946% | +0.420% | +11.486% | +0.050% |
| h1024-flat | 21 | -2.709% | -1.917% | -3.394% | +0.000% | +0.090% |
| h1024-nested | 7 | -5.812% | -4.430% | -5.812% | +0.038% | -0.029% |
| h1024-shared-flat | 7 | -0.490% | +0.003% | -0.447% | -0.181% | -0.273% |
| h1024-shared-nested | 7 | +0.122% | +0.023% | +0.198% | +0.000% | -0.054% |
| h32-bindings | 21 | -10.744% | +1.272% | -2.307% | -0.155% | +0.097% |
| h32-flat | 21 | +4.492% | +4.032% | +4.283% | +0.000% | +0.131% |
| h32-nested | 21 | +1.297% | +1.072% | +1.232% | +0.000% | -0.065% |
| h32-shared-flat | 21 | +1.491% | +0.168% | +1.451% | -0.206% | -0.178% |
| h32-shared-nested | 21 | +0.833% | +0.337% | +0.646% | -0.181% | +0.023% |

## Separate resource evidence

Resource products are separate release libtests. The baseline adds
`collection-lease-observation`; the candidate adds that feature and
`fragment-head-memo-index`. Observation implies `test-observability` and the
allocator's `count-allocations`; these diagnostics cannot supply ordinary CPU
or instruction evidence. The bounded resource freeze asserts exact HEAD and
a clean source tree before and after builds. Its actual Cargo artifact feature
closures and executable hashes are retained, not inferred from command flags.

```sh
cargo test --release -p dreamvm-term --lib --no-run --message-format=json \
  --features collection-lease-observation
cargo test --release -p dreamvm-term --lib --no-run --message-format=json \
  --features collection-lease-observation,fragment-head-memo-index
```

Bounded diagnostic executable SHA-256:

| Baseline | Candidate |
| --- | --- |
| `f5012cc219a16cf6afd53910d5b7cb69803138f80066c8967bb406d48d49ccb4` | `dd3ad5f1202e8235c7d3a08c33afec002c6d6c984948492b3a746cc04d92faa5` |

The temporary observer isolates memo backing in Other while graph production
stays in Processes. Counts cover memo allocation/reallocation calls, not all
graph work. Live-byte observations are requested backing bytes after insert.
Every fresh diagnostic process completes one memo with its expected digest
and zero live memo bytes after drop. The two passes separately observe call
counts and accounted requested bytes. Independent nested cardinality is twice
the head count; binding cardinality is heads plus one, so 64 heads need not be
the last linear case.

| Heads | Shape | Vec calls | Bounded calls | Vec live bytes | Bounded live bytes | Promotion overlap bytes |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | Independent nested | 1 | 1 | 256 | 256 | 0 |
| 1 | Bindings | 1 | 1 | 256 | 256 | 0 |
| 32 | Independent nested | 5 | 5 | 4096 | 4096 | 0 |
| 32 | Bindings | 5 | 5 | 4096 | 4096 | 0 |
| 64 | Independent nested | 6 | 7 | 8192 | 16656 | 12432 |
| 64 | Bindings | 6 | 6 | 8192 | 8336 | 12432 |
| 65 | Independent nested | 7 | 7 | 16384 | 16656 | 12432 |
| 65 | Bindings | 6 | 6 | 8192 | 8336 | 12432 |
| 1024 | Independent nested | 10 | 11 | 131072 | 266256 | 12432 |
| 1024 | Bindings | 10 | 10 | 131072 | 133136 | 12432 |

The promotion overlap is sampled after successful fallible Map reserve and
before draining the Vec. It is actual simultaneous live requested container
storage, not a true allocator peak inside reallocation. At 1,024 independent
nested heads the selected memo requests 135,184 additional live bytes and one
additional allocation call. Bindings add 2,064 bytes with no extra call. The
larger independent scratch buys the measured CPU improvement and bounded
search, not a memory saving. Whole-command RSS cannot causally attribute these
memo bytes. Earlier all-Map diagnostics remain historical evidence only.

## Selection and limits

Production and ordinary owning tests now use the same bounded implementation.
The experiment feature, unbounded Vec control and temporary resource observer
are deleted; Git tags preserve their source. The existing fixed-work consumer
and 64/65 promotion, fallible refusal/retry, strong-custody, identity and
complexity laws remain. Documentation effect is maintainer-only: no public API
or BEAM behavior changes. This closes this memo choice, not S5, preserving Minor,
remaining literal preparation, or future structural work. No general VM speed,
input-frequency, whole-runtime recovery, or RSS-saving claim follows.
