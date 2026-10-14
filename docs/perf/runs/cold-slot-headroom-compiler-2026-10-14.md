# Cold-slot headroom in a compiler rebuild, 2026-10-14

Retain the current cold-slot growth policy. Extra headroom produces a small
median CPU shift with overlapping ranges, essentially unchanged executed
instructions, and no demonstrated peak-memory improvement. This evidence
does not justify the additional capacity policy. It does not establish
performance equivalence or rule out a benefit on other workloads.

The [raw samples, executable identities, and exact runner sources](cold-slot-headroom-compiler-2026-10-14.json)
preserve the complete comparison. The
[construction census](compiler-construction-census-2026-10-14.md) motivates
this experiment but supplies no timing evidence.

## Decision and products

The private `dreamvm-term/perf-cold-slot-headroom` candidate changes one
decision: when required cold slots exactly reach a power-of-two boundary,
reserve the next power of two instead. Fitting constructions retain their
existing path. Representability checks and the existing slot cap remain;
the candidate adds no unsafe code, logical heap debit, or collection policy.

Both executables are ordinary default release builds from the same frozen
source, with only this direct-crate feature differing. The source includes
the upstream performance work available at measurement time. It predates
the subsequent service and initialization integration. The experiment source
is retained in Git on `experiment/term-cold-slot-headroom`; the candidate is
not selected into production.

## Method

Use the committed Plug/Bandit fixture with provisioned offline dependencies,
pinned OTP 29.0.5 and Elixir 1.20.3. Before each sample, remove only the
application's build directory outside the timed child. Each command starts
a fresh VM and runs `mix compile --verbose`, including startup, dependency
checking and compiler loading. It is not an isolated application-compiler
measurement.

All three workers acknowledge the quiet interval. Both products run on CPU 2
with the powersave governor. Symmetric warmups precede seven interleaved A/A
and seven A/B pairs. Every sample compiles the expected application sources,
produces the pinned-reference artifact names, and agrees on the exact hashes
of both BEAM files and the application file. This establishes agreement
between products, not byte identity with OTP's compilation.

Child CPU is independent `wait4` user-plus-system accounting for the actual
CLI child. Peak RSS also describes that child. User-mode instructions,
cycles, and the separately retained perf task-clock include the Python RSS
observer and CLI. Perf task-clock with `:u` is not user-only child CPU.

## Results

| Metric | A/A median change | A/B control median | A/B candidate median | A/B change |
| --- | ---: | ---: | ---: | ---: |
| Child CPU, seconds | -0.146% | 28.866516 | 28.728761 | -0.477% |
| User-mode instructions | +0.002% | 314,165,698,471 | 314,126,462,891 | -0.012% |
| User-mode cycles | -0.107% | 145,948,501,115 | 145,256,469,384 | -0.474% |
| Child peak RSS, KiB | -0.713% | 383,356 | 383,176 | -0.047% |

The A/B CPU ranges are 28.788061 to 28.954168 seconds for control and
28.626846 to 28.852117 seconds for candidate. Instruction, cycle, and RSS
ranges overlap as well. The median CPU shift alone does not establish a
work reduction that pays for extra growth behavior. No per-resident retained
memory or moving-construction counts are measured here, and no original
historical performance row is closed.

The stopping condition is met: keep the simpler current policy rather than
expand this capacity experiment. The census remains useful for choosing a
different construction boundary; it does not require this physical remedy.
