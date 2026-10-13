# ADR 0024: `unsafe-jit` is DEFAULT-ON in the shipped binary

Status: Accepted (amended by ADRs 0042, 0044, 0049, and 0050)
Date: 2026-07-02

Amended 2026-08-09 by ADRs 0049 and 0050: this decision has three exact
execution eras.

- Current production, before Slice 5b, keeps `unsafe-jit` in the shipped
  executable's default features and admits only `LegacyOwningAbi12` through
  `LegacyPerHookBindingV1`.
- Slice 5b ends that default-on legacy era. It deletes owning-term native
  admission and invocation, makes every generated route interpreter-only, and
  permits the legacy product tag only as rejection data for stale artifacts.
  An existing feature name or compiler tool grants no callable authority.
- Only after C1, the completed C3 resident cutover with production `RunLease`,
  and the initial C5 statepoint packet may a new exact product execute. Its
  product-specific unsafe boundary is initially default-off and needs fresh
  ADR 0009 evidence. It becomes default-on only through an explicit later
  decision, unless that C5 ADR itself supplies the evidence and deliberately
  amends this default posture.

The replacement cannot inherit this decision's feature composition,
measurements, default status, or opt-out contract merely because it shares JIT
lowering or the `unsafe-jit` name.

Amended 2026-08-08 by ADR 0042: the evidence-backed default applies only to
the closed `LegacyOwningAbi12` execution product. It does not authorize native
ABI major 2, the reserved `ExecutionWordV1` family, or any replacement unsafe
boundary. A replacement requires fresh ADR 0009 evidence before activation or
a default-on decision.

Amended 2026-08-08 by ADR 0044: the default continues to select only the
`LegacyPerHookBindingV1` executable-memory and publication bridge. ADR 0044's
inactive `ObjectModule` loader constructs and seals text and material mappings
through safe APIs, adds no unsafe feature, and inherits none of this ADR's
execution measurements. It grants no invocation or publication authority.
Any later activation still requires a separate decision and fresh ADR 0009
evidence for the unsafe execution seam it uses.

Amends ADR 0009's default-off posture for ONE feature: the `dreamvm-cli`
`unsafe-jit` feature (the type-specializing Cranelift leaf/loop/recursion JIT)
joins the binary's default feature set. Builds on ADR 0009 section 5 (the
feature entered CI on measured evidence), ADR 0017/0018 (the JIT is the dispatch
closer), and ADR 0023 (the v0.7 parity-or-better goal). The `unsafe-arena`
default-on flip (C15) is the direct precedent: a feature-gated unsafe
subsystem graduates to the shipped default once its evidence is in, and
the flag's remaining role is OPT-OUT.

## Context

The steward's stated intent (recorded in the perf program) was always
"`unsafe-jit` is the INTENDED default once proven a real net win; the feature
flag exists so safety-conscious users can opt OUT." This ADR records that the
evidence gate is now met, and flips the default.

The evidence chain (verbatim numbers + method in
`docs/perf/experiments/jit-net-win.md`, `jit-recursion-deopt.md`,
`docs/perf/status.md` "The 4-lane parallel batch"):

- **Compute wins are multiples.** Leaf-parallel 1.64x (parscale); Tier-2
  self-tail loops 6x (gc_stress); non-tail self-recursion 2.56x (fib, from
  JIT-neutral to 257ms in one arc: Shape-1 unwind-to-interp + Y-operand inline
  loads + burst tuning). Recursion covers most real Erlang compute.
- **Correctness is exhaustively gated.** The compiled subset's 4-part gate
  (differential incl. deep-raise stacktraces, scheduler fairness across
  yield/resume, GC-survival under the moving collector, the live-hook
  regression), the Trim and pdict admission rejections, the deopt backstop,
  and the interp-vs-JIT equivalence suite pinning every JIT'd op. An
  uncompiled function is an interpreted function (always correct).
- **The real serving path is green on the JIT binary.** The full gated
  acceptance battery (3-node TLS cluster 11/11, LiveView deep wire 9/9,
  channels, Phoenix features, HTTP/2, LiveDashboard, cross-node remote
  monitors) passed 0-FAILED on the `unsafe-jit` build: the same clean-env
  full-suite bar the N=CPU default-flip lesson demands.
- **The residual cost is characterized, small, and not code.** Pure
  message-passing pays ~2-3% (pingpong.escript; was 9.3% before the
  skip-bitmap, const-generic dispatch split, and lazy X-bank growth each
  removed their slice). Three attribution rounds pinned what remains as
  UNIFORM binary-carrying cost (shape-identical profiles, total task-clock
  +1.9%, no attributable symbol): the icache/layout price of carrying the
  Cranelift code, not a hot path.

## Decision

`default = [..., "unsafe-jit"]` in `crates/dreamvm-cli/Cargo.toml`. The
shipped `dreamvm` binary runs the JIT.

The opt-out contract: `--no-default-features --features
unsafe-arena,embedded-otp,embedded-elixir` builds the pure-interpreter
variant (the safe-execution build; ~2-3% faster on pure message-passing,
multiples slower on compute). CI keeps that surface green (the repurposed
`unsafe-jit` job builds it every push).

Weighing the residual: the ADR-0019/0023 gating basket is the real-app class
mix, where compute is always present and the JIT is decisively net-positive; a
pure router/broker node (the one shape that pays the ~2-3% with no offsetting
win) has the documented opt-out. Blocking the default on "win-or-neutral on
every conceivable microbench" would gate it on a bar no code-carrying feature
can meet.

## Consequences

- `just preflight` / the CI `preflight` job now build and test the JIT surface
  as the default; the dedicated CI job covers the interpreter-only opt-out +
  the equivalence suite.
- Perf A/Bs comparing "DREAM default" to C BEAM now measure the JIT build;
  interpreter-floor comparisons must opt out explicitly.
- Legacy-product JIT increments before 5b land behind the same admission gates
  on the current default path. A post-5b product instead follows the amendment
  above and cannot inherit this default.
- `AbiHeader` prefix compatibility inside the legacy product cannot extend
  this evidence to another execution product. Exact product equality is a
  separate prerequisite under ADR 0042.
- Keeping the same `LegacyOwningAbi12` product cannot extend this evidence to
  ADR 0044's safe mapping owner, reclaim boundary, text store, or publication
  path. Safe loader construction adds no feature and needs no unsafe evidence,
  but these measurements activate none of it. Any later unsafe invocation or
  publication change requires its own evidence even when emitted semantics and
  ABI stay fixed.
- If a regression class surfaces that the acceptance battery + equivalence
  suite did not catch, the flip is a one-line revert; pre-1.0 there is no
  compat obligation on build flags.
