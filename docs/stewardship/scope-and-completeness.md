# Scope and completeness

What "ready" means for a DREAM milestone, and how scope decisions
within a milestone get made.

## The shape of DREAM's scope

DREAM is a VM, not a toolbox. Its scope is milestone-shaped, not
crate-shaped: each milestone (v0.1, v0.2, ... v0.5+) has a
deliverable that ships **complete and fit for purpose within its
declared scope** before the next milestone begins.

The milestone deliverables are non-negotiable once committed; per-
crate scope within a milestone is where the in-vs-out decisions
get made. See `docs/design/02-roadmap.md` for the milestone arc
and `~/projects/dreamvm-docs/roadmap/discussion.md` for the
exploration that informed it.

## What "ready" means

A DREAM milestone is ready when:

- **The milestone's success criterion runs end-to-end.** v0.1:
  `dreamvm-cli run factorial.beam fact 20` prints
  `2432902008176640000`, matching C BEAM. v0.5: the Phoenix
  LiveView clustered acceptance test passes against a 3-node
  DREAM cluster.
- **Every crate involved has a scope doc with `Status: ready`.**
  Per ADR 0005's release-readiness checklist; the walk is not
  skippable.
- **All disciplines satisfied for landed work.** Real `.beam`
  fixtures, differential oracle against C BEAM for any
  behaviour-matching crate (ADR 0008), no panics on user input,
  no fabrication, layer rule clean.
- **Performance bounded by declared budget.** Per-crate budget +
  measurement, not vibes. See `performance-bar.md`.
- **No silent BEAM divergence.** The differential oracle is
  green on the curated fixture set; any documented divergences
  are additive extensions that pure-BEAM code does not observe.

The version number on a milestone is bookkeeping, not a stage. We
do **not** ship "partial v0.1" followed by "more complete v0.2."
Each milestone is complete within its declared scope; the next
milestone adds capability.

## In-scope vs out-of-scope

Every scope-doc *Out of scope* entry is classified as one of:

### Out of domain (permanent)

A principled scope cut. The crate (or milestone) is deliberately
not the place for this. These are scope-defining decisions, not
deferrals.

Examples:

- "Hot code reload" is out of domain for v0.1 -- it lands v0.3
  per the roadmap.
- "Cranelift JIT" is out of domain for `dreamvm-interp` -- the
  interpreter is the interpreter; JIT lives in
  `dreamvm-jit-cranelift` at v0.4.
- "C NIF ABI compatibility" is out of domain for DREAM v0.x --
  the strategy is curated Rust reimplementation per
  `~/projects/dreamvm-docs/c-nif-compat/`.

Out-of-domain entries do not carry an engineering reason because
they are not engineering-deferred; they are scope-defining. The
right home is named explicitly (a different crate, a later
milestone, or "no crate / never").

### Deferred (engineering-bounded)

In-domain functionality the milestone or crate would naturally
ship, but does not, for a concrete engineering reason. The bar:

- "Blocked on `erly-erldist-tokio` Wave 2 landing." Concrete
  upstream dep.
- "Needs a benchmark we have not built; the perf-budget number
  would be guessed." Measurement gap.
- "Requires the differential oracle infrastructure that ships
  with v0.2." Tooling not yet there.
- "OTP source is ambiguous; we have an open issue filed and
  await clarification." Ecosystem dependency.

The bar a deferred reason does **not** clear:

- "No internal DREAM crate consumes this yet." Polls the wrong
  audience -- the audience is `.beam` files compiled by real
  Erlang / Elixir / Gleam code, not DREAM's own roadmap.
- "We will get to it in a later milestone." Without a concrete
  engineering blocker, that is incompleteness, not a deferral.
- "The API shape is uncertain; we want a consumer to anchor
  it." Pre-1.0, shape is the cheapest thing to change. Pick
  the most OTP-faithful shape and ship; refine on contact.
- "I have not written it yet." Incompleteness wearing a
  deferral costume.

A deferred entry is honest backlog. It tells future contributors
that this is a known gap with a real reason, not a deliberate cut
and not a soft "maybe later."

## The compatibility test

For any candidate in-scope item, the test is:

> Would a `.beam` file produced by a reasonable Erlang / Elixir /
> Gleam program in production rely on this behaviour?

If yes, the behaviour is in scope and must match C BEAM. The
internal DREAM roadmap does not get a vote.

For extension features (typed mailboxes, native Rust processes,
JIT), the test is different:

> Does this feature make DREAM more useful than C BEAM for the
> three consumer profiles in `posture.md`, without breaking
> BEAM compatibility for code that does not opt in?

If yes, the extension is in scope but lands per the milestone
roadmap, not opportunistically.

## What this means for the release-readiness walk

ADR 0005's release-readiness checklist gets a mandatory bullet:
every *Out of scope* entry is classified. Out-of-domain entries
have a one-line reasoning. Deferred entries have a specific
engineering reason that is **not** "no internal consumer yet" and
**not** "we will get to it later." A scope doc that fails this
walk does not clear the ready bar.

When in doubt, the question to ask is: "if a Phoenix application
running on real OTP today were ported to DREAM tomorrow, would
this scope cut surprise its author?" If yes, the cut is wrong; if
no, the reasoning is sound.

## What this does not change

- **No skipped tests / fixtures / oracles.** A deferred entry
  with an honest engineering reason is still subject to the rest
  of the project's disciplines when it lands. We do not ship
  in-scope features with weaker tests to make the in-scope set
  bigger.
- **No mission creep across crate boundaries.** If a candidate
  feature really belongs in a different crate (a different
  layer, a different milestone), classify as out of domain and
  point at where it lives instead.
- **No silent compat divergence.** "We don't ship this BIF yet"
  is honest; "this BIF behaves slightly differently" is not.
  Differential testing surfaces divergences; we close them or
  document them as additive extensions.
