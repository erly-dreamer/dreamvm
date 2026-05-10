# rizer plan

The rolling-resolution plan. Detail decreases with distance from
*Now*. Past items are pruned; the doc is forward-looking.

Target: <=150 lines. Far-term sections stay short by design --
detail in *Eventually* is a smell.

See `loop.md` for how to update this file.

## Update protocol

- Work moves *out* of *Now* when complete (deleted, not struck
  through).
- Items move *into* *Now* from *Up next* when work begins.
- *Recent discoveries* gets distilled and emptied at each loop
  step. A non-empty discoveries section after a commit means the
  loop was not followed.
- *Eventually* mostly points at the roadmap; do not duplicate
  the roadmap here.

## Now

**MD5 retrofit per ADR 0013, remaining crates.** ADR 0013
landed the workspace hash policy (`md-5 = "0.10"` from
RustCrypto). The retrofit shipped for two of the three
deferring crates in commit `14724d7`:

- ~~`rizer-disk-log`~~ -- shipped: `DiskLogEntry` exposes
  `payload_offset` / `payload_size` / `stored_md5`,
  `DiskLogSegment::verify_entry_md5` verifies against
  recomputed digest. Note: per OTP's `disk_log_1.erl:96-104`
  the per-large-item MD5 covers the 4-byte size word only,
  not the payload -- documented as a load-bearing surprise
  in the scope doc.
- ~~`rizer-ets-snapshot`~~ -- shipped: `EtsSnapshot::verify_md5`
  returns `Option<bool>`; real-fixture differential proof
  against `ordered-set-typical` (OTP-generated digest)
  returns `Some(true)`.

Remaining work:

1. **`rizer-dets`** -- v9(c) header MD5 verification over
   the documented header span. Different format from
   disk_log / ets-snapshot; held back from the previous
   chunk for due care. Reference:
   `~/github/erlang/otp/lib/stdlib/src/dets_v9.erl` -- find
   the `header_md5` / `md5_check` paths and the byte span
   the digest covers. Add `md-5 = { workspace = true }` to
   the dets crate, surface `verify_header_md5` (or similar
   shape per the format), update scope-doc Deferred entry
   to remove the v9(c) MD5 deferral, add unit tests.

2. **`rizer-beam-format`** (candidate, separate from the
   above) -- the BEAM module's `Attr` chunk records an MD5
   attribute (`vsn`) that OTP uses for module-version
   identity. Whether to verify it requires understanding
   what bytes OTP hashes (`compile.erl` -- the digest is
   computed over the forms list, not arbitrary; spec at
   `lib/compiler/src/compile.erl` `module_md5/1` or
   similar). Currently exposed as raw bytes by
   rizer-beam-format. Verification lands as a sibling
   `verify_module_md5` method or a free function. Lower
   priority than rizer-dets because no deferring open
   question; this is a "make-the-toolbox-richer" follow-on
   rather than a deferred-work-completion follow-on.

## Up next

The roadmap at-a-glance table at the bottom of `02-roadmap.md`
is the source of truth for shipped / anticipated / candidate.

**v0.2 follow-ons:** rizer-core-erlang (text parser),
rizer-fprof (aggregator), rizer-xref (functions-mode).

**Anticipated:** rizer-types (the BDD lattice), plus the
phase 8 batch -- rizer-behaviours, rizer-edoc, rizer-exdoc,
rizer-elixir-ast, rizer-project-lock.

**Candidates** (well-shaped, deps ready, sequencing open):

- Static format coverage: rizer-cover (.coverdata),
  rizer-app-src (.app.src), rizer-beam-disasm (BEAM Code
  chunk -- the largest single gap, multi-week chunk),
  rizer-msacc, rizer-instrument.
- Phase 9.5 live family: redbug-style live tracing
  (rizer-trace-live), live profiler triggers
  (rizer-{c,e,f}prof-live, rizer-msacc-live,
  rizer-instrument-live), runtime-only queries
  (rizer-process-info, rizer-system-info, rizer-pg,
  rizer-global, rizer-net-kernel, rizer-supervisor,
  rizer-app-runtime, rizer-persistent-term).

**Cleanup sweep:** existing scope docs use "deferred until
a consumer surfaces" language for live / control adapters
that are now `candidate` under the toolbox philosophy
(rizer-cprof-control, rizer-eprof-control,
rizer-fprof-trace, etc). Reclassify and cross-reference
phase 9.5 entries.

## Eventually

Phases 7-11 of `docs/design/02-roadmap.md`. Detail there, not
here. Pull items into *Now* as they come into view.

## End state

`rizer` is "as far as we want to take it" when the foundations
have proved solid through real use, the applications worth
building exist (cluster explorer, HCR safety, possibly more),
and the maintenance burden is sustainable. There is no formal
finish line; the maintainer declares done. Until then, the loop
runs.

## Open questions

- **First foundation crate to hit 1.0.** All foundation and
  protocol crates now at v0.1 ready. `rizer-etf` is the
  confirmed leading 1.0 candidate: exercised without surface
  gaps across phases 3, 6, and 7. Trigger is a consumer that
  wants the SemVer / Hyrum's Law contract ADR 0007 names; none
  exists yet. Revisit when one appears.
- **`LowLevelInstruction` consolidation.** rizer-relup
  defines a strict-subset enum to type-enforce the relup
  invariant; rizer-appup defines a unified enum carrying
  both high-level and low-level. Reconciliation
  (probably splitting rizer-appup::Instruction into
  HighLevel + LowLevel + a sum) earns its place when
  rizer-hcr-safety confirms which representation
  consumers prefer. Not earned at v0.1.
- **Deferred-benchmark ADR.** All three protocol crates and
  most format crates v0.1-readied with workload-described
  performance budgets and Criterion benchmarks deferred.
  Pattern is consistent across most crates. ADR not yet
  earned -- a future crate that breaks the pattern (must
  measure at first release because a consumer's latency
  budget forces it) is the contrast point that earns the
  ADR.
- ~~**MD5-deferral / hash-crate ADR.**~~ Resolved by ADR 0013.
  Workspace consensus: `md-5 = "0.10"` for MD5, `sha1` /
  `sha2` from RustCrypto when SHA surfaces, `blake3` for
  internal caching, `ring` declined. Retrofit chunk in
  *Now* above.

- **rizer-spec-diff per-position consumer-facing data.** The
  internal classification compares per-position to produce
  the `ParameterNarrowed` verdict, but the consumer-facing
  variant is per-function. Per-position exposure lands when
  `rizer-types` provides typed-lattice support. Details in
  `docs/crates/rizer-spec-diff.md` Deferred section.

Crate-specific open questions live in the *Open questions*
section of each crate's scope doc under `docs/crates/`. Pull
the relevant scope doc when working on that crate; the
questions are not duplicated here.

## Recent discoveries

(empty)
