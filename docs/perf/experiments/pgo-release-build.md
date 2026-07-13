# PGO release build -- profile-guided optimization erases the JIT carrying cost

- **Lever**: build the release binary in two phases -- an instrumented build
  trains on the committed perf rigs, then the final binary is rebuilt with the
  merged profile (`-Cprofile-generate` / `-Cprofile-use`).
- **Status**: LANDED 2026-07-02 as `just release-pgo` (the release-build
  recipe; NOT part of the per-commit gate -- it costs two full release builds
  plus training runs, ~10 min).

## Motivation

Three attribution rounds on the `unsafe-jit` default-on question ended at
"uniform binary-carrying cost, no attributable symbol" (`jit-net-win.md`):
the JIT build's residual ~2-3% on pure message-passing was code layout /
icache, exactly the class PGO exists for. Zeek's
`offline-specialization-and-build-profiles` doc named the PGO/LTO build
profile as its one v0.7-actionable sub-item; the triage agreed.

## Method

`just release-pgo`: instrumented `cargo build --release -p dreamvm-cli`
(default features = JIT per ADR 0024), training runs over the committed
gate-basket shapes (pingpong 200K, gs_pingpong 100K, parscale 8/3/200K,
mscheduler_stress, fib(28) via `dreamvm run`, gc_stress 5M -- message-passing,
gen_server, compute-parallel, cross-scheduler boxed delivery, native
recursion, Tier-2 loops), `llvm-profdata merge` (the rustup `llvm-tools`
component -- the SYSTEM llvm-profdata may be a different LLVM major and is not
used), then the `-Cprofile-use` rebuild.

## Result (quiet box, 5-7 round interleaved min+median, plain vs PGO, same source)

| workload | plain (min/med) | PGO (min/med) | delta |
|---|---|---|---|
| pingpong.escript 400K | 2237 / 2295 | **2014 / 2043** | **~11%** |
| fib:fib/1 32 (dreamvm run) | 268 / 285 | **216 / 222** | **~22%** |
| gs_pingpong.escript 300K | 4363 / 4408 | **3726 / 3781** | **~14%** |

Correctness sanity: fib(30)=832040, gc_stress(1M)=1500004500000,
mscheduler_stress=56238336 -- all match.

**The default-on asterisk is erased and inverted:** the PGO'd JIT binary
(pingpong ~2043ms) is FASTER than the plain-interpreter build (~2196-2228ms
this session) on the one workload class where the JIT build had been paying a
carrying cost. fib's day total: 657ms (morning, recursion-cliff-neutral) ->
222ms PGO = **~2.9x**.

## Notes / boundaries

- The profile-use build emits missing-profile warnings for cold functions --
  expected (training covers the hot basket, not the whole VM).
- The training set is fully in-repo (rigs + fixtures), so the recipe is
  reproducible; profiles are NOT committed (built fresh per release).
- Per-commit CI keeps building the plain release (PGO is a release-artifact
  recipe, not a gate); a nightly PGO'd-binary perf job is a possible follow-on.
- Follow-on candidates: BOLT on top of PGO (post-link layout), and a
  `-Ccodegen-units=1 -Clto` sweep combined with the profile (unmeasured).
