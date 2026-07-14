# Periodic cross-cutting audit

> Agent-operational. Human contributors: start with `CONTRIBUTING.md`.

A maintainer-triggered, inward-facing sweep that looks *across* crates
along one axis at a time. It exists because the buildout template
spreads holes as faithfully as it spreads patterns: a flaw introduced
once (a decode-only oracle, a deferral costume, a duplicated client
shape, a scope doc that overstates undone work) propagates by copying,
and neither per-commit review (`loop.md`) nor per-crate review ever
sees across the seam. Sweeping one axis over every crate does.

## How this is run

**On demand, by the maintainer.** This is *not* part of the working
loop -- it is deliberately not wired into `loop.md`, not a per-commit
gate, and not auto-scanned. The maintainer triggers a pass (typically
when a template-propagated issue surfaces, at a phase boundary, or
before a batch of related releases). A pass picks one or more axes
below, dispatches an agent to sweep that axis across the whole
workspace, and routes findings to their durable destinations
(`plan.md` *Recent discoveries* -> reclassified must-build items /
scope-doc fixes / new `Open questions`).

It is the periodic, cross-cutting sibling of
`docs/upstream-footguns.md` (which is scanned when touching a domain).
This doc is scanned when you want to know "did this class of mistake
spread."

## Why it earns its place

Real instances where one flaw had propagated across many crates,
each invisible to per-crate review and caught only by an axis sweep:

- **Decode-only oracles**: format/protocol crates that round-tripped
  against their own model but never byte-compared the *encode*
  direction against OTP (erldist, rpc) -- the same gap copied from the
  buildout template.
- **Deferral costumes**: in-domain features parked behind "no consumer
  yet / shape uncertain" across many scope docs' *Deferred* sections.
- **`-live` RPC-client duplication**: ~18 crates each re-implementing
  the same client struct + `DEFAULT_RPC_TIMEOUT` + drive loop with no
  shared base.
- **Scope docs overstating undone work**: scope/audit docs claiming a
  feature is "must build" / "anticipated" / "in flight" when the code
  already shipped it (three separate instances in one session).

## Seed checklist (axes)

Each axis is "sweep this question across every crate." Add axes as new
template-propagated classes surface; prune ones that stop recurring.

1. **Scope-doc claims vs code state.** For each crate, verify the scope
   doc against the actual code *before trusting it*: `Status` matches
   reality; "Must build before ready" entries are genuinely unbuilt
   (not already complete in a dependency); "Pending implementation"
   and "anticipated" sections are still pending; enum/variant
   completeness claims hold. Scope docs are written ahead of
   implementation and rarely walked back, so they drift toward
   claiming work *undone* when it is *done* -- the inverse of normal
   stale-docs. Grep the code; do not take the prose at face value.

   **Now partly mechanized:** the *ready/must-build coherence* half --
   a `Status: ready` crate must not still list pending "Must build
   before ready" items -- is enforced by `cargo xtask
   check-roadmap-status` (part of `preflight`). So this axis no longer
   needs to hand-check that; focus the sweep on the parts tooling
   *cannot* catch: must-build items that are secretly already-done
   (in this crate or a dep), and -- the subtler flavor -- must-build
   entries whose *described shape* assumes source data or a dependency
   capability that does not actually exist (e.g. a diff over fields the
   parent crate doesn't expose; a finding over data that lives in
   source, not the cited `.app`/`.beam`). Those are judgment calls the
   gate can't make.

2. **ADR property-claims vs code.** ADRs safely assert *decisions*, but
   when an ADR asserts a *runtime property of the system* (e.g.
   ADR 0024's "the Node-bound pid makes peer-side `process_info` and IO
   routing honest"), that claim can rot silently -- ADR 0024's was
   unmet until `Rpc::with_self_pid` shipped much later. For each ADR,
   identify property-claims (vs decision-claims) and confirm the code
   actually delivers them, or flag the claim as "intended, not yet
   verified."

3. **Oracle-direction completeness.** Any crate that *writes* bytes to
   OTP (not just decodes) needs its encoder differentially tested, not
   only round-tripped against our own model. Sweep for byte-writers
   whose oracle is decode-direction-only. (`test-discipline.md`.)

   **Swept clean (post-#18):** the protocol/format codecs that own wire
   encoding all byte-verify their encoders against OTP captures --
   `erly-etf` (`etf_oracle_roundtrip`: `reencode(decode(otp)) == otp`),
   `erly-epmd` (encoder output vs captured `req_hex`), and now
   `erly-erldist` + `erly-rpc` (the `'p'`-path / identity-canon
   byte-compare oracles added in #18 -- erldist Open Q10, rpc Open Q5).
   The remaining oracle-bearing crates are decoders/parsers with no wire
   encoder (`beam-format`, `cookie`, `elixir-dbgi`, `elixir-spec`,
   `erl-ast`, `symbols`) -- decode-only is correct for them. The
   phase-9.5 BIF-codec crates (`erly-supervisor`, `erly-sys`,
   `erly-code`, ...) do not own a protocol oracle: they build
   application-level call terms encoded by the now-verified
   etf/rpc/erldist layer, and their call correctness is a *functional*
   differential (the realotp suite proves a live OTP server accepts the
   call) plus structural unit tests -- a per-BIF byte oracle would be
   redundant. erldist's `'D'` atom-cache encode path (Open Q10) is also
   covered, *functionally* not byte-exact: slot assignment is
   encoder-private (the decoder learns slots from the wire), so a byte
   compare against OTP's `'D'` header is the wrong tool -- the realotp
   `connect_and_rpc_call_returns_node_name` test asserts live OTP decodes
   erly's `'D'` frame instead. No residual. Re-sweep if a new
   protocol-owning encoder crate lands.

4. **Deferral-discipline costumes.** Sweep every scope doc's *Deferred*
   / *Out of scope* sections for "no consumer yet", "shape uncertain",
   "we'll get to it later" reasoning on in-domain functionality. Each
   is either must-build-before-ready or honestly out-of-domain.
   (`scope-and-completeness.md`.)

5. **Identity / pattern duplication.** Sweep for copied-not-shared
   shapes: local `TermDescription` / `expect_*` helpers that should
   `pub use` from `erly-etf`; per-crate client/driver structs that
   should share a base; same-named twin types across a dependency edge
   (e.g. `erly_erldist::NodeDownReason` vs
   `erly_node_blocking::events::NodeDownCause` -- legitimately distinct, but
   needing an explicit mapping, not silent coarsening).

6. **ADR-0010 misapplication.** Sweep for source-text scanner crates
   citing ADR 0010 ("view-crate oracle inheritance") to justify "no
   oracle" -- that pattern only applies to view-over-format crates,
   not text scanners.

7. **Citations resolve (fabrication).** Every OTP-source citation in a
   scope doc or source comment must point at a file/function that
   actually exists -- the `no fabrication` discipline. The tell that
   surfaced this axis: `erly-app-resource`'s `api_funs` cited
   `xref_parser.erl`, a file that does not exist in OTP-29, and the
   typed `ApiSurface` modelled a property with no provenance anywhere
   (it rode all the way to `ready`). High-signal mechanical check:
   extract the distinct OTP-source basenames (`.erl/.hrl/.c/.h`) cited
   across `docs/` and `crates/*/src/`, and confirm each exists in
   `~/github/erlang/otp` (or rebar3/relx/elixir for those few). A cited
   *file that exists nowhere* is the strong fabrication signal; line
   numbers within real files rot harmlessly and are low-signal.
   Triage: most not-found basenames are erly's own fixtures (in
   `crates/*/tests/fixtures/`, `oracles/`), regex artifacts (e.g. `b.c`
   from `<a.b.c>` pid notation), or notes about *removed* fixtures --
   those are fine. Only a cited file that exists in neither OTP nor the
   erly tree, presented as a real reference, is a finding.

   **Swept clean (174 cited OTP basenames):** `api_funs`/`xref_parser.erl`
   was the only OTP-citation fabrication and is already removed; the
   sweep found no siblings. One stale *internal* reference was fixed
   (`experiment_final.erl` in `capability-family-shape.md`, which named a
   trace-live oracle fixture that does not exist; the real fixtures are
   `dbg-lifecycle-{process,ip-port}-tracer.erl`). Re-sweep when a batch
   of new OTP-cited crates lands.

8. **Backlog grooming.** Walk `docs/process/backlog.md` and keep it from
   becoming a graveyard -- the failure mode every backlog doc has. For each
   entry: is it **done** (close it -- delete, the git log is the record)?
   **stale** (the premise changed, or it was a speculative "investigate if it
   improves" note nobody committed to -- delete it; an uncommitted musing is
   noise, not backlog)? **ripe** (its trigger fired, or it is now the highest
   -value next thing -- promote it toward `plan.md` *Now*)? Force the question
   on anything parked across multiple audits with no movement and no trigger:
   it is either honestly out-of-domain (state that and drop it) or it gets
   scheduled. Also confirm the survey pointers still resolve -- a per-crate
   pointer whose scope-doc *Deferred* entry was removed (because the work
   landed) is itself a "done, close it" finding. This axis is what makes the
   `plan.md` / `backlog.md` / scope-doc split hold over time; without it the
   queue just grows in a different file.

9. **Open-questions mechanism-claim drift.** Many scope-doc *Open
   questions* explain a problem by naming a *mechanism* (e.g. "blocks
   on `-noshell` boot because user_drv has no shell"). Months later,
   the same problem investigated under realotp turns out to have a
   different mechanism (the real eprof / fprof hang was group-leader
   inheritance from the rpc:call worker, not `-noshell` -- the dead-
   pid GL footgun documented in `upstream-footguns.md`). The text
   in the Open Q is then doubly stale: it diagnoses the wrong cause,
   AND -- because the mitigation followed the wrong diagnosis -- the
   real fix shipped under a different framing. Sweep: for each Open Q
   that names a *mechanism* (vs an open *design* question), confirm
   the cited mechanism is the one that actually fires. If the real
   mechanism is now elsewhere (footguns doc, an ADR), rewrite the
   Open Q to point at the right diagnosis. Tell: an Open Q that has
   sat unresolved for multiple audits while siblings hit the *same
   observable problem* is the strong signal that the diagnosis is the
   wrong one. The 2026-06 sweep's `erly-eprof-blocking` Open Q5
   rewrite (`-noshell` -> GL inheritance) is the worked example.

10. **`Status: anticipated` + empty `src/` = correctly anticipated,
    not a flip candidate.** Methodology note for axis 1: when sweeping
    `Status: anticipated` crates for readiness-flip candidates, check
    `src/` first. A crate at `anticipated` with 0 `src/` (or just
    `lib.rs`-as-manifest) is genuinely anticipated and must NOT be
    flipped; the readiness pass should leave it alone. The 2026-06
    tokio readiness sweep originally false-positive flagged
    `erly-app-control` (0 `src/`, a BYO-substrate runtime as named future consumer) as
    needing a flip. Only `Status: anticipated` + non-stub `src/` is
    the actual flip target. The future CI-gate enhancement (mentioned
    in `backlog.md`) will mechanise this check.

## Routing findings

Findings go through the same routing as `loop.md` step 6: bugs /
surprises -> `plan.md` *Recent discoveries*; in-domain gaps -> the
crate scope doc's must-build; cross-cutting queued work -> `backlog.md`;
per-crate queued work -> the crate scope doc's *Deferred* (with a survey
pointer in `backlog.md`); discipline drift -> the relevant `stewardship/`
doc; genuinely-undecided -> `plan.md` *Open questions*. When a sweep fixes
one instance of a class, it fixes (or files) the siblings in the same pass
-- that is the entire point.
