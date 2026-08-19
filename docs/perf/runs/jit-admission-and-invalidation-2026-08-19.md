# JIT admission on a compile workload: the threshold is not the defect, 2026-08-19

The [`compile:forms/2` attribution](erlang-compile-forms-attribution-2026-08-19.md)
recorded, as an incidental result, that the JIT costs 58% more instructions than
it saves on a repeated Erlang compile, with Cranelift and regalloc2 at 28.6% of
the profile, and filed it as a "big code, low reuse" case for the admission
policy to answer. **The hypothesis is wrong.** Reuse on this workload is fine.
What destroys it is that a `code:load_binary/3` anywhere in the VM throws the
entire JIT cache away, so the same 218 functions are compiled about eleven times
each and the amortisation window is truncated to a median of 18 native entries.

Every number below is a release build on the shipped **arena** collector arm
(`unsafe-arena`), embedded OTP profile, jemalloc, `perf stat -r 5 -e
instructions:u,task-clock:u`, AMD Ryzen AI MAX+ 395, 32 logical CPUs. The host
carried other agent lanes and a workspace build sweep throughout, so
instructions carry the verdict and task-clock is colour only. Every
configuration in the main table was measured in **one** interleaved session,
subject and controls alternating under the same load, rather than re-running a
subject later on a quieter box; the threshold sweep is a second such session and
its shipped-threshold row reproduces the first to within 0.01%.

## The two probes

`cperf2` is the attribution run's probe verbatim: scan, parse, `compile:forms/2`,
`code:load_binary/3`, each iteration under a distinct module name. `cperf3` is
the same probe with the load replaced by `byte_size(Bin)`: identical compile
work, no module publication. Marginal cost per compile is `(N=12 - N=4) / 8`.

The interpreter does not care which one it runs: with `unsafe-jit` off, the two
probes cost 1714.9 M and 1713.8 M instructions per compile, a 0.06% difference.
A module load is essentially free on the interpreter's marginal path (its 20 ms
is a code-server round trip, not user instructions). **Every difference between
the two probes on a JIT build is the JIT reacting to the load.**

## The measurement

Marginal instructions per compile, one session, all four configurations
interleaved. `DREAM_JIT_HOTNESS` sets the hotness threshold; the default is 8.

| configuration | cperf2 (load between compiles) | cperf3 (no load) |
| --- | ---: | ---: |
| `unsafe-jit` OFF (separate build) | 1 714.9 M | 1 713.8 M |
| `unsafe-jit` ON, `DREAM_JIT_HOTNESS` = u32 MAX (admits nothing) | 1 578.1 M | 1 578.4 M |
| `unsafe-jit` ON, `DREAM_JIT_HOTNESS=512` | 1 575.8 M | 1 831.6 M |
| `unsafe-jit` ON, shipped threshold 8 | **2 625.2 M** | **1 611.4 M** |

Against the admission-off control in the **same binary**, which isolates the
admission decision from the build:

| | with a load between compiles | without |
| --- | ---: | ---: |
| shipped threshold 8 | **+1 047.1 M (+66.3%)** | **+33.0 M (+2.1%)** |

**Interleaving one module load multiplies the JIT's cost on this workload by
31.7x.** Cycles agree: 1 046.7 M per compile with the load against 600.0 M
without, on a 630.9 M interpreter floor.

The admission-off control is real: `DREAM_JIT_DUMP_DIR` emits zero `.clif` files
under it.

## Where the excess goes

An instrumented build accumulated, per `module:function/arity`, hook entries,
entries that found compiled code, compiles, and nanoseconds inside
`compile_function_with_ext`. The instrument was a measurement build only and is
not in the tree; the exact diff and both raw censuses are the
`-census.patch`, `-census-load.tsv` and `-census-noload.tsv` sidecars beside
this record.

| | cperf2 (load) | cperf3 (no load) |
| --- | ---: | ---: |
| code-load epoch clears observed by the hook | 45 | 34 |
| distinct MFAs reaching the hook | 1 598 | 1 653 |
| successful compiles | 2 274 | 592 |
| time inside the compiler | 1.127 s | 0.300 s |
| native entries | 167 791 | 171 929 |
| compile time amortised per native entry | **6.72 us** | 1.74 us |
| median native entries per successful compile | **18.2** | 43.0 |

The two probes produce the **same** amount of native execution, 167 791 against
171 929 entries, from 3.8x the compiling. The compile-time delta (1.127 s minus
0.300 s, over twelve compiles: 69 ms each) accounts for essentially all of the
79.9 ms per compile of excess task-clock the same-binary A/B measures. On this
workload the JIT's native execution is a wash and its entire marginal cost is
Cranelift.

Cost-effectiveness across the 185 MFAs that ran native at all, cperf2:

| native entries per successful compile | MFAs | compiles | compile time | share | native entries |
| --- | ---: | ---: | ---: | ---: | ---: |
| never entered | 28 | 296 | 0.136 s | 12.0% | 0 |
| under 4 | 27 | 290 | 0.128 s | 11.3% | 637 |
| 4 to 16 | 57 | 493 | 0.249 s | 22.1% | 4 268 |
| 16 to 64 | 48 | 485 | 0.253 s | 22.5% | 18 686 |
| 64 to 256 | 44 | 561 | 0.286 s | 25.4% | 73 743 |
| 256 and over | 9 | 149 | 0.054 s | 4.8% | 70 457 |
| rejected, marked interpreter-only | 1 026 | 1 146 | 0.021 s | 1.9% | 0 |

Roughly 46% of all Cranelift time buys under 5% of the native entries, and 12%
of it compiles code that is never entered even once. Rejection is cheap: the
admission scan bails early, so re-deriving 1 146 "this cannot be compiled"
verdicts costs 21 ms in total. The interpreter-only cache is not a lever.

## The mechanism

`CraneliftLeafJit::sync_epoch` (`crates/dreamvm-jit-cranelift/src/compiler.rs`)
clears `compiled`, `static_entries`, both fallback maps, `call_counts` and
`deopt_counts`, and resets every dispatch slot, whenever the VM's
`CodeLoadEpoch` differs from the value the hook last observed. That epoch is
**VM-global**: `dreamvm-sched`'s `run_loop::module_load`, `code_service` and
`beam` bump it on every module publication, including a lazy autoload of an
unrelated module.

The cache key does not need that. `CacheKey` is `{module, RuntimeModuleIdentity,
function, arity}`, and `RuntimeModuleIdentity` is the SHA-256 of the complete
`.beam` input (or a process-local discriminator for a synthetic module). It is
content-addressed: an entry compiled for `beam_ssa_opt` cannot be satisfied by
any other bytes, whatever else the VM has loaded since. The generation-crossing
hazard the epoch guards against is already closed by the key for local code, and
by the versioned per-MFA dispatch slot plus `emit_ext_epoch_guard` for
cross-module calls, and that guard is emitted only at `CallExt` /
`CallExtOnly` / external-tail sites, not at region entry, so a leaf with no
external calls carries no epoch dependence at all.

The census shows what the global clear costs in practice. `sets:new/0` was
compiled 28 times in a run that never reloaded `sets`. Of the 218 MFAs compiled
on cperf2, 94 were compiled exactly 12 times: once per iteration, once per
load.

**The clear makes the policy wrong in both directions at once.** Too eager,
because the 218 functions that do clear the bar are recompiled about eleven
times each. Too conservative, because the counters reset with everything else:
cperf3 admits 276 distinct MFAs where cperf2 admits 218, so 58 functions that
are called enough over the whole run never accumulate 8 calls inside any single
window. The same mechanism produces both faces.

That second face shows up on its own during boot. `dreamvm elixir -e
'IO.puts(Enum.sum(1..100))'` takes 40 epoch clears and compiles 9 functions for
8 ms of Cranelift: module loading resets the counters faster than any function
can warm up, so the JIT is effectively absent from every module-loading phase.

## The threshold sweep

Same binary, `DREAM_JIT_HOTNESS` swept, marginal instructions per compile, and
the compile count from `DREAM_JIT_DUMP_DIR`:

| threshold | cperf2 M ins | cperf2 compiles | cperf3 M ins | cperf3 compiles |
| ---: | ---: | ---: | ---: | ---: |
| 8 (shipped) | 2 625.0 | 2 334 | 1 611.2 | 639 |
| 16 | 2 379.3 | 1 736 | 1 607.9 | 544 |
| 32 | 2 243.5 | 1 276 | 1 621.1 | 379 |
| 64 | 2 196.5 | 1 088 | 1 640.3 | 323 |
| 128 | 1 880.6 | 316 | 1 646.3 | 214 |
| 512 | 1 575.8 | **0** | 1 831.6 | 114 |
| u32 MAX | 1 578.1 | 0 | 1 578.4 | 0 |

Raising the threshold does reduce the loss on cperf2, monotonically, by
admitting less. It reaches the interpreter floor at 512, where it has compiled
**nothing at all**, so it is not a better policy but the same admission-off
control under another name.

It is not free on the other side. On cperf3, where the JIT has an intact
amortisation window, 512 costs 16.0% more instructions than admitting nothing,
against 2.1% at the shipped threshold: functions that were going to be compiled
anyway pay 512 interpreted calls first. A threshold high enough to protect the
churning workload is high enough to hurt the one the JIT is for.

## Verdict

**The admission policy is not wrong, and no default should move on this
evidence.** `JIT_HOTNESS_THRESHOLD = 8` is size-blind (there is no cost model on
the candidate at all) and that is a real gap, but it is not what this
workload measures. With the amortisation window intact the same threshold on the
same functions costs 2.1%, inside the range where a compile workload is simply
not what a baseline JIT helps. The threshold sweep confirms it: every setting
that improves the churning case does so by disabling the JIT, and the setting
that would protect it regresses the non-churning case.

**The defect is the invalidation policy.** A VM-global cache clear on every
module publication is disproportionate to a content-addressed cache key, and on
any workload that interleaves module loads with execution it converts a
break-even JIT into a 66% instruction loss and suppresses admission during boot.
The actionable follow-up is to scope invalidation to the module that was
actually published, which is carried in the backlog. It is not a lane-scoped
change: retained text interacts with ADR 0042's generation bindings and with the
dispatch-slot generation, and the runtime arc's 5b switch will disable generated
routes before a C5 product reopens the question. The measurement is what
survives, and it says the C5 product needs an invalidation policy keyed to what
changed, not a hotness threshold keyed harder.

Two secondary results are recorded so they are not re-derived:

- The interpreter-only verdict is content-addressed and permanent, and it is
  re-derived after every clear: 1 146 attempts for 1 026 facts. It costs 21 ms
  of 1.127 s. Correct to fix, worth nothing.
- Preserving `call_counts` alone would not help. It moves the recompile earlier,
  it does not remove it.

## Unattributed observation, flagged not chased

With admission disabled, the `unsafe-jit` build retires **8.0% fewer**
instructions per compile than the build without the feature (1 578.1 M against
1 714.9 M on cperf2, 1 578.4 M against 1 713.8 M on cperf3, both probes, both
directions, one session). The feature is supposed to add a seam, not remove
work. Every JIT-versus-interpreter comparison drawn across the two binaries
therefore carries an 8% systematic offset in the JIT's favour, which is why the
verdict above uses the same-binary admission-off control instead. Whether this
is codegen luck or something structural in the interpreter's `unsafe-jit`
configuration is not established here.

## Reproducing

`cperf2.erl` is quoted in full in
[erlang-compile-forms-attribution-2026-08-19.md](erlang-compile-forms-attribution-2026-08-19.md),
with `run/1` taking `[Iters, PathAtom]` so the CLI term parser can carry the
path. `cperf3.erl` is that file with the module renamed and one substitution:

```erlang
%% cperf2
    {ok, Mod, Bin} = compile:forms(Forms, [binary, return_errors]),
    T3 = now_ms(),
    {module, Mod} = code:load_binary(Mod, "nofile", Bin),
    T4 = now_ms(),

%% cperf3: identical compile, no module publication
    {ok, Mod, Bin} = compile:forms(Forms, [binary, return_errors]),
    T3 = now_ms(),
    _ = byte_size(Bin),
    T4 = now_ms(),
```

`probe58.erl` is `SHUTDOWN_ORDER_PROBE` from
`crates/dreamvm-host-runtime/tests/embedded_application_boot.rs`, lifted
verbatim. Both probes are compiled once with the `mise.toml`-pinned `erlc` and
run through `--pa`, so every build executes identical bytecode.

```sh
# marginal instructions per compile, one configuration
perf stat -r 5 -e instructions:u,task-clock:u \
  ./dreamvm run --pa "$J" cperf2 cperf2:run/1 "[12,'$J/probe58.erl']"
perf stat -r 5 -e instructions:u,task-clock:u \
  ./dreamvm run --pa "$J" cperf2 cperf2:run/1 "[4,'$J/probe58.erl']"

# admission-off control, and the compiled-function census
DREAM_JIT_HOTNESS=4294967295 ...
DREAM_JIT_DUMP_DIR=/tmp/clif ...   # one .clif per compile

# the interpreter control
cargo build --release -p dreamvm-cli --bin dreamvm --no-default-features \
  --features unsafe-arena,embedded-otp,embedded-elixir,embedded-source,alloc-jemalloc
```
