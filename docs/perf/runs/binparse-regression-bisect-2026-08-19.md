# Where the binary-parse row's 2.95x went, 2026-08-19

The [JIT-less comparator run](jit-less-comparator-2026-08-19.md) reported, as an
incidental finding, that the maintained `binary parse` subsystem row costs 2.95x
what it did on 2026-08-02 and that nobody had bisected it. This record bisects
it.

**The answer is two commits, not one, and both are deliberate correctness
changes.** Neither is a mistake to revert. One of them, though, is not a
slowdown at all: it exposed a JIT admission heuristic that was calibrated
against the reduction model it replaced, and that heuristic is a separable,
actionable follow-up.

| step | commit | date | row | factor |
| --- | --- | --- | ---: | ---: |
| baseline | `1461a5bf5` | 2026-08-02 | 47.985 B | |
| | `e8ea91003` | 2026-08-03 | 48.327 B | |
| **1** | **`db49f3006`** `fix(workspace): preserve BEAM compiler semantics` | 2026-08-03 | 74.992 B | **1.552x** |
| | `3a0a70e30` | 2026-08-10 | 76.022 B | |
| **2** | **`416ab6b58`** `fix(interp): charge reductions per call, as OTP does, not per instruction` | 2026-08-10 | 133.662 B | **1.759x** |
| tip | `79ce11555` | 2026-08-19 | 140.131 B | 1.048x |

The two attributed steps multiply to 2.730x of the measured 2.920x. The
remaining 1.070x is spread across the rest of the window in movements too small
for a single commit to own, and was not chased.

## How this was measured

Every number is a release build on the shipped **arena** collector arm
(`unsafe-arena`), embedded OTP profile, jemalloc, AMD Ryzen AI MAX+ 395, 32
logical CPUs, `perf stat -e instructions:u`. The workload is
`scripts/perf-subsystems.sh`'s `binary_parse` row expression verbatim,
`subsys_binparse:run(1048576, 200)` behind `dreamvm erl +S 1 -noshell`, and
every run's answer is checked against
`{1048576,33816576,4096,4097,1044480}` before its counter is read.

Figures here are **raw**, not boot subtracted. Boot is 1.123 B on this row's
`+S1` configuration at the tip, so 140.131 B raw is 139.008 B net against the
maintained page's 139.013 B. Raw was used because the bisect oracle needs one
command and one threshold, and a 90 B threshold separates a 48 B row from a
133 B one with no help from a subtraction. The overall factor is 2.920x raw
against the page's 2.947x net, the difference being the boot term that survives
in the raw ratio.

Three things were held fixed across all 778 candidate commits so that only DREAM
source moved:

- **The fixture.** `subsys_binparse.beam` is staged from the tip rather than
  from each checkout. The OTP pin bump of 2026-08-07 regenerated it at the same
  1416 bytes but not the same bytes, and that is a variable this question does
  not want.
- **The compiler.** `mise` exports `RUSTUP_TOOLCHAIN=1.95.0`, which overrides
  `rust-toolchain.toml`, so every build used rustc 1.95.0 even though the pin
  moved from 1.94.0 to 1.95.0 inside the window. A rustc bump is therefore not
  a candidate here and was not tested as one.
- **erly.** The path dependency resolves to one checkout for every build.

Two things were deliberately **not** held fixed, because holding them would have
been the fiction:

- **The embedded OTP.** Each commit builds against the OTP its own `mise.toml`
  pins, resolved into `DREAM_EMBED_OTP_ROOT`. `dreamvm-cli`'s build script fails
  closed on a mismatch, so this is also the only way old commits build at all.
  Neither attributed step sits at the pin bump.
- **Host load.** The one-minute load average ranged from 12 to 30 across the
  sweep. This row is fixed work with no wall-clock deadline in it, so
  `instructions:u` is invariant to that, as the comparator run measured on this
  same row. Two independent builds of `416ab6b58` measured 133.662 B and
  133.671 B, 0.007% apart, and the five separately built commits on its plateau
  span 133.657 B to 133.672 B, 0.011%.

### One build repair was needed

A 91-commit rebased span, `4afc90107..3e0f55f7d`, does not compile: the rebase
left `io_device_precheck` asking for a `ProcessTable` that the same rebase had
already replaced with `ResidentOps`. `3e0f55f7d` is the one-line fix and says so
in its own message. The bisect script applies that one line to the working tree
before building inside the span and restores the file afterwards. It changes the
signature of a precheck that runs once per `io:format` call and cannot reach the
parse loop. Without it the bisect could only have returned a 91-commit range,
and `416ab6b58` is inside that range.

## Step 1: `db49f3006`, and it costs what it says it costs

`fix(workspace): preserve BEAM compiler semantics` (2026-08-03) replaced the
`fail` label on `bs_start_match` with a three-way `BsStartMode` (`Branch`,
`NoFail`, `Resume`) carried down from the BEAM compiler's own distinction, and
deleted a short circuit whose comment named this exact row:

```rust
// Resume-in-place no-op (binary-parse hot path): the compiler threads the
// context linearly through the SAME register (`bs_start_match3 x -> x`), ...
let resume_in_place = matches!(src, Operand::Register(r) if *r == dst)
    && peek_operand(src, process)?.as_match_context().is_some();
if resume_in_place { process.ip += 1; return Ok(()); }
```

After the change, only `BsStartMode::Resume` returns without work. Any other
mode that finds a match context in its source allocates a fresh one at the
current cursor:

```rust
// OTP's internal match context is itself a bitstring. Starting again from
// one allocates a fresh context at the current cursor; only the explicit
// `resume` mode above performs an allocation-free move.
if let Some(ctx) = value.as_match_context() {
    store_register(dst, Term::match_context(ctx.clone()), process)?;
```

`subsys_binparse:walk/2` executes one `bs_start_match` per recursive call, so
the row runs that path 200 x 262,144 = 52.4 M times.

**The step is real work, and it is present with and without the JIT.** Both
sides were built twice, once on default features and once with no `unsafe-jit`:

| arm | full row | `only_walk` probe |
| --- | ---: | ---: |
| `e8ea91003` jit | 48.332 B | 33.880 B |
| `e8ea91003` nojit | 116.637 B | 101.588 B |
| `db49f3006` jit | 74.990 B | 59.451 B |
| `db49f3006` nojit | 143.770 B | 127.582 B |

The absolute cost the commit adds is 26.66 B on the JIT arm and 27.13 B on the
JIT-less arm, agreeing to 1.7%, which is what a shared-path change should look
like: the same freshening was applied to the interpreter, the IR lowering and
the Cranelift shims in one commit. Divided over 52.4 M executions it is about
510 instructions per `bs_start_match`, which is a match-context allocation with
its refcount traffic and its drop.

**Verdict: a deliberate BEAM-semantics trade.** The deleted short circuit was
unconditional on mode, and the commit's whole subject is preserving the
compiler's branch, no-fail and resume distinction rather than inferring it from
the register shape. Recovering the row here means proving that `walk/2`'s
`bs_start_match` is genuinely a `Resume` and lowering it as one, not restoring
the old inference.

## Step 2: `416ab6b58` did not make anything slower

`fix(interp): charge reductions per call, as OTP does, not per instruction`
(2026-08-10) is a reduction-accounting parity fix. It is closed by
`crates/dreamvm-cli/tests/dream_reduction_model_diff.rs` against the pinned OTP,
and on this row it lands the counter on OTP's number:

| engine | GCs | reclaimed words | reductions |
| --- | ---: | ---: | ---: |
| pinned OTP 29.0.5 | 13 | 935,149 | 5,665,335 |
| `3a0a70e30` (parent) | 26 | 1,169,692 | 38,203,272 |
| `416ab6b58` | 22 | 1,168,232 | 5,679,774 |
| `79ce11555` (tip) | 26 | 1,169,692 | 5,679,777 |

`subsys_binparse:run(1048576, 20)`, same staged fixture on all four. Reductions
were 6.74x OTP's before the commit and are 0.25% from OTP's after it. Heap size,
GC count and reclaimed words barely move, so the collector is not involved.

**Built without the JIT, the two sides of this commit are the same VM.**

| arm | row | `nojit`/`jit` |
| --- | ---: | ---: |
| `3a0a70e30` jit | 76.059 B | |
| `3a0a70e30` nojit | 144.994 B | **1.906x** |
| `416ab6b58` jit | 133.672 B | |
| `416ab6b58` nojit | 146.854 B | 1.099x |

144.994 B against 146.854 B is 1.3% apart. **The interpreter did not get 1.76x
more expensive; the row lost a 1.9x JIT win it had been getting.**

### What the row lost, and why

`Process::jit_pick_slot` chooses each slot's dispatch monomorphization
(`run_slot::<true>` with the leaf-JIT hooks live, or `run_slot::<false>`, which
is byte identical to the interpreter-only build) from whether the previous slot
actually ran any generated code. A process that spends
`JIT_IDLE_SLOTS_TO_DISABLE = 3` consecutive slots with zero native runs is
demoted, and stays demoted for `JIT_REARM_SLOTS = 64` slots before one trial
slot.

That heuristic was calibrated when a slot was roughly 4,000 dispatched
instructions, because a reduction was roughly an instruction. After the fix a
slot is 4,000 *calls*, so it covers far more instructions and there are 6.74x
fewer of them per unit of work. The binparse loop has exactly one native-eligible
call per iteration, `walk/2`, followed by a long `lists:foldl` over 4,097
sub-binaries that runs no generated code at all. Under the old model the
native walk spanned many slots and kept the counter alive; under the new one it
does not, the fold's slots demote the process, and the hot walk runs
interpreted.

The demotion is directly observable on **one binary**, `416ab6b58`, by adding
and removing the fold leg:

| loop shape | jit | nojit | `nojit`/`jit` |
| --- | ---: | ---: | ---: |
| `only_walk` | 60.977 B | 130.744 B | **2.144x** |
| `no_fold` (walk, matches, split) | 63.499 B | 134.021 B | **2.111x** |
| `full` (adds the `foldl`) | 126.828 B | 138.724 B | 1.094x |

The JIT is worth 2.1x on the walk right up until the fold is interleaved with
it, at which point the same binary keeps only 1.09x. Nothing about the walk
changed; what changed is whether the process is allowed to reach the generated
body.

A leave-one-out decomposition across the commit says the same thing from the
other side. Each row removes exactly one phase from the real loop:

| loop shape | `3a0a70e30` | `416ab6b58` | ratio |
| --- | ---: | ---: | ---: |
| `only_walk` | 61.034 B | 61.152 B | 1.002 |
| `no_split` | 62.485 B | 62.428 B | 0.999 |
| `no_fold` | 63.639 B | 63.506 B | 0.998 |
| `no_walk` | 8.339 B | 8.263 B | 0.991 |
| **`full`** | **76.272 B** | **126.817 B** | **1.663** |

**Every leg and every three-phase subset is unchanged across the commit.** Only
the complete four-phase loop moves. A cost that appears solely in the
interleaving, and only when the JIT is available, is a scheduling-heuristic
effect and cannot be a change to any of the operations themselves. (These
figures come from a probe module that re-expresses the loop, so its `full` sits
about 5% below the maintained row; the probe is used only for comparisons
within itself.)

Profiles agree. On `3a0a70e30`, `dreamvm_jit_cranelift::shims::*` plus the
`[JIT]` map account for 29.1% of samples; on `416ab6b58` they account for
0.74%. Both binaries *compile* `subsys_binparse:walk/2`: a
`DREAM_JIT_DUMP_DIR` run emits `jit_subsys_binparse_walk_2` on both. Admission
is not the problem. Entry is.

That recalibration has since been done, and half the row came back:
`jit-demotion-recalibration-2026-08-19.md`.

**Verdict: a correct fix that exposed a stale heuristic.** The reduction model
is right and is differential locked; it should not move. `JIT_IDLE_SLOTS_TO_DISABLE`
and `JIT_REARM_SLOTS` are what is stale, and recalibrating them against the
corrected reduction model is a tuning question with no parity content. It is
queued rather than done here: it is a change in `dreamvm-interp`'s hot loop, it
needs its own before-and-after across the maintained rows rather than this one,
and this row is not the only consumer of that heuristic.

## What this does not do

This is an attribution, not a rebaseline. The status page's `binary parse` cell
stays superseded, and the `socket receive, list` improvement in the same window
stays unattributed.

`DREAM_JIT_HOTNESS` does not exist at either bisected commit, so the
same-binary admission-denied arm the comparator run uses is unavailable here;
every JIT-off number above is a second binary built without `unsafe-jit`. An
early attempt to use the env var on these commits silently did nothing, and the
`DREAM_JIT_DUMP_DIR` file count is what caught it.
