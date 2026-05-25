# Triage

How proposed work gets evaluated against the stewardship docs.

Sources of proposed work are many: design proposals, refactor
ideas, library upgrades, scope-doc additions, ADR drafts,
"while I was in there" cleanups, observations from review
passes. The flow below applies regardless of source. The
underlying docs (`posture.md`, `goals-and-non-goals.md`,
`scope-and-completeness.md`, `trust-model.md`, `resilience.md`,
`performance-bar.md`, `simplicity.md`, `test-discipline.md`,
`ecosystem-citizenship.md`, and the `roadmap/` items) are the
authority on each axis; this file is a consolidated routing
tool.

## Outcomes

For any proposed work, one of:

- **Do.** Aligned with a stated goal, addresses a real bug, or
  is plain maintenance hygiene that does not warrant a
  stewardship-level question.
- **Defer to a roadmap item.** Real concern tied to a
  considered direction not currently scheduled. Append to the
  relevant `roadmap/<item>.md` "Observations" section as
  context for when the work is taken up.
- **Decline.** Misframed against the trust model, defends
  against speculative futures or impossible states, asks for
  work without the evidence the relevant doc requires, or
  otherwise lands on a stated non-goal.

## Routing flow

For a piece of proposed work, run these in order. First match
wins.

1. **Layer-rule violation.** Does the work add a dependency
   that `cargo xtask check-layers` would reject, or rely on one
   that already does? If the work is otherwise sound, the layer
   rule is signalling that a dep needs to move; treat as a
   stewardship question and surface to the maintainer. Do not
   add xtask exceptions. See `simplicity.md` (`Layer cuts are
   load-bearing`).

2. **Identity-type fork.** Does the proposal define a parallel
   atom / module / pid / ref / term type because the existing
   `rizer-symbols` shape does not fit? Decline as proposed; the
   resolution is to update `rizer-symbols`, not to fork. ADR
   0004.

3. **Sans-io violation.** Does the proposal add a runtime
   (tokio, async-std, blocking I/O directly in the state
   machine) to a foundation, protocol, or capability codec crate?
   Decline; the runtime lives in an adapter crate. ADR 0002
   (narrowed by ADR 0028). The same applies to threading
   primitives, timers, sockets, and file I/O at those tiers.
   Tokio is welcome at the I/O adapter, pool, client, node, and
   host tiers per ADR 0028.

4. **Salsa creep into a foundation crate.** Does the proposal
   add salsa wiring to a foundation crate? Decline; salsa lives
   in a `<base>-salsa` adapter crate. ADR 0003.

5. **Trust-model misframe (adversarial input).** Does the
   proposal assume an *adversary* designing inputs to exploit a
   parser or state machine (DoS-by-construction, malicious BEAM
   bytes designed to overflow caps, malicious dist peer past
   cookie auth)? Decline; reference `trust-model.md`. The
   exception is a wedge or panic on adversarial input -- that is
   resilience, not trust-model.

6. **Resilience axis (malformed-but-accidental input).** Does
   the work address a real things-go-wrong path that fails
   ungracefully (parser OOM on a corrupt-but-not-malicious BEAM,
   state-machine panic on a malformed peer message, decode error
   silently swallowed, deadlock in an adapter, broken-pipe
   wedge) or inconsistency between resilience patterns the
   codebase already uses? Do; reference `resilience.md`.

   The boundary with rule 5 matters: malformed input from an
   accidental source is resilience-axis. Crafted-to-exploit
   input is trust-model-axis. Crashes from the former are bugs
   to fix; from the latter are out of scope until the trust
   model widens.

   Conversely, does the proposal add defensive layers for
   conditions that cannot occur given surrounding invariants?
   Decline.

7. **Performance: redundant work or wrong data structure with
   readability preserved.** Consolidating redundant traversals,
   picking the right collection for an access pattern, removing
   a clearly unnecessary clone. Do; reference
   `performance-bar.md`. Do not require a benchmark for this
   class.

8. **Performance: clever encoding or big-O without realistic
   N.** SmallVec for compound atoms, custom interner for
   `Arc<str>`, "this is O(n) on a hot path" without a profile,
   optimization on idle paths. Decline absent measurement;
   reference `performance-bar.md`.

9. **Toolbox-completeness: in-domain feature missing from a
   release.** Does the proposal add functionality a reasonable
   third-party tool builder or service developer in this
   crate's domain would expect, currently classified as out of
   scope? Run the tool-builder test in
   `scope-and-completeness.md`. If the test
   passes (in domain, no concrete engineering reason to defer),
   the feature is in scope; classify the existing *Out of
   scope* entry honestly (out-of-domain or deferred with an
   engineering reason) and either implement the feature before
   the crate ships ready, or move it to a deferred entry with a
   real engineering reason.

   This rule is the load-bearing addition that distinguishes
   rizer from a roadmap-driven half-product. "No internal rizer
   crate consumes this yet" is **not** a sufficient reason to
   leave an in-domain feature out of a release. Every release
   is complete and fit for production within its declared
   domain.

10. **Toolbox-completeness: out-of-domain ask.** Does the
    proposal ask for a feature that is genuinely out of the
    crate's domain (a higher-tier concern, a different protocol
    family, a non-rizer responsibility)? Decline; reference
    `scope-and-completeness.md` and point at where the concern
    actually belongs (an existing crate, a future crate, an
    adapter, a separate project per `posture.md`).

11. **Shapeless new crate.** Does the proposal add a new crate
    whose responsibility is unclear, whose domain overlaps with
    an existing crate, or whose notional consumer profile
    cannot be articulated? Decline as proposed; the resolution
    is to sharpen the shape (or fold the work into an existing
    crate). Adding a *focused* new crate without a named
    consumer is welcome -- the toolbox grows that way, and the
    `-sync` / `-salsa` adapter crates are the canonical example
    of "split out so each stays focused" rather than "wait for
    a named consumer." See `scope-and-completeness.md`'s
    "On adding new crates" section.

12. **API stability hardening pre-1.0.** `#[non_exhaustive]`,
    `#[must_use]` blanket additions, sealed traits. Decline;
    reference `goals-and-non-goals.md`. These happen in a
    single planned sweep at the 1.0 cut, not piecemeal.

13. **Refactor without forcing function.** "Module is too
    long," "this trait should be split," "this directory has
    too many files." Decline absent a real change that the
    existing shape cannot accommodate cleanly; reference
    `goals-and-non-goals.md` and `simplicity.md`.

14. **Test-discipline divergence.** Mocking OTP for speed,
    replacing real fixtures with constructed inputs for "test
    velocity," skipping the differential oracle for a format or
    protocol crate, chasing a coverage percentage. Decline;
    reference `test-discipline.md` and ADR 0008.

15. **Backwards-compat or stability ask pre-1.0.** "We should
    not rename this because downstream pinning." There is no
    downstream pinning yet; pre-1.0 we rename. Decline as
    framed; if the deeper concern is a missing 1.0 plan, that
    is a separate stewardship question.

16. **Speculative deployment shape.** Multi-tenant rizer-based
    services, browser-grade isolation, CI sandboxes consuming
    adversarial BEAMs. Defer to `roadmap/shared-service-mode.md`
    if it fits there; otherwise decline as a non-goal.

17. **Discipline-enforcement gap.** Does the proposal surface a
    place where stewardship docs claim a discipline is enforced
    but the enforcement is missing or weakened (a `cargo deny ||
    true`, an absent CI step, a "convention" that has drifted)?
    Do; align the enforcement with the claim or update the docs
    to match reality. Documented-but-not-enforced is the worst
    of both worlds.

18. **Runtime / sync-vs-async axis.** "Should this concern be
    sync or async?" -> see ADR 0028. Tokio is first-class at
    the I/O adapter, pool, client, and node tiers; sans-io
    stays at foundation / protocol / codec.

19. **Capability crate shape.** "Should this capability be one
    crate, two, or three?" -> see ADR 0029. The canonical shape
    is three (codec + sync client + async client). Lifecycle-
    shaped crates may stay single-crate per ADR 0017's carve-out.

20. **Local protocol participation.** "Where should this 'host
    the protocol locally' concern live?" -> see ADR 0031.
    `rizer-X-host-{blocking,tokio}` crate at layer 8, NOT in
    `rizer-node-{blocking,tokio}`.

21. **Crate naming.** "How should this new crate be named?" ->
    see ADR 0032. Adapter-suffix everywhere; `-blocking`,
    `-tokio`, `-host` precede the runtime suffix.

22. **Pool idle-CPU draw.** "How should the pool perform on a
    Raspberry Pi?" -> see ADR 0030. Worker threads parked in
    `select(2)` at kernel level; zero idle CPU.

If nothing matches and the work is plain maintenance -- typo
fixes, doc-comment alignment with current code, dead-code
removal, obvious self-consistency restorations -- the default is
to do it without a stewardship category. The flow earns its
keep on the harder cases: declining speculative defenses,
recognizing trust-model misframes, distinguishing toolbox
completeness from speculative scope.

## When the docs need updating

If the proposed work feels stewardship-level (a real direction
question, a new constraint, a posture the docs have not yet
taken) but does not match any axis above, that is a signal the
docs are missing a category. Surface the question to the
maintainer rather than improvising a category, and update the
docs once the direction is settled.

The docs decay when every novel question gets shoehorned into
the closest existing axis. They stay useful by being explicit
about what they cover and acknowledging when they do not cover
something.

## Specific callouts versus general guidance

Specific concrete questions ("why is `rizer-etf`'s decoder
written as a slice walker rather than streaming," "why does
`rizer-symbols` not expose interner statistics") have answers
in `docs/by-design.md`, not in the stewardship docs. by-design
is the digest of specific decisions that recur; stewardship is
the generalized guidance.
