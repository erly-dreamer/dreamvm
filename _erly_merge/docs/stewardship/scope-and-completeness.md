# Scope and completeness

What "complete" means for a erly crate, and how we decide what
is in scope versus out of scope. This is the doc that
distinguishes a toolbox crate from "scaffolding for our own
roadmap."

## The tension this resolves

Two principles pull against each other in every scope decision:

- **No speculative work.** Don't build features without a
  reason. Ship narrow, ship correct. The general YAGNI posture
  pushes this way.
- **Toolbox-grade completeness.** A reasonable third-party
  tool builder or service developer reaching for the crate to
  do tangentially-related work should not bounce off because
  the surface they expected is missing. The audience in
  `posture.md` is "people writing static analysers, deployment
  systems, observability agents, language servers, forensic
  tools, custom RPC clients, and long-running Rust-side
  services that participate as BEAM cluster peers" -- not us,
  and not the next erly crate on our roadmap.

Without an explicit resolution, the YAGNI side wins silently:
"out of scope" decisions get made against "does our next crate
need it" rather than "does the audience need it." Crates ship
covering ~40% of their domain with the missing pieces dressed
up as principled cuts.

## What "ready" means

A erly crate is ready when it is **complete and fit for
production use within its declared domain.** This is the bar
for *every* release we cut, not a milestone we move toward.

Concretely, ready means:

- The public surface covers what a tool builder or service
  developer reaching for this crate's domain would expect.
  The tool-builder test below is how we check.
- No obvious footguns. A reasonable user cannot stumble into
  incorrect behaviour or broken invariants by using the API
  as advertised.
- All disciplines satisfied for the work that landed: real
  fixtures, round-trip property tests, differential oracle
  for format and protocol crates (ADR 0008), no panics on
  user input, no `unwrap` outside tests, no fabrication.
- Performance bounded by a declared budget against a declared
  workload. Cold-path "don't be embarrassing" is acceptable
  when named (see `performance-bar.md`).
- The scope doc reflects reality: every Scope claim has a
  corresponding implementation; every Out-of-scope entry is
  classified honestly (see below).

The version number on a release (`v0.1`, `v0.2`, eventually
`v1.0`) is bookkeeping, not a stage. Pre-1.0 we rename and
restructure freely as we learn (ADR 0007 specifies what 1.0
commits to and the trigger). We do **not** ship "partial v0.1"
followed by "more complete v0.2." Every release is complete
and fit for production within its declared domain; the next
release adds capability, not basic completeness.

A status of `v0.1 ready` in a scope doc means "this crate is
ready -- complete and fit for production within its declared
domain -- and the version number we have assigned to its first
release is 0.1." It does not mean "partial first release, more
to come."

## The two axes of "out of scope"

Every entry in a scope doc's *Out of scope* section is
classified as one of:

### Out of domain (permanent)

A principled scope cut. The crate is deliberately not the place
for this. These are decisions, not deferrals; they describe
what *kind* of crate this is.

Examples:

- "Sans-io: we do not ship a runner." This is what kind of
  crate this is.
- "TLS dist." That is a different protocol on top.
- "Adversarial-input hardening." Trust model is users running
  their own toolchains.
- "Group-leader redirection beyond the local self-pid." That
  is a higher-level concern than wire shape.

Out-of-domain entries do not carry an engineering reason
because they are not engineering-deferred; they are scope-
defining. A future release of this crate does not pick them
up; a different crate does, or no crate does.

### Deferred (engineering-bounded)

In-domain functionality that a reasonable tool builder or
service developer would expect, but which the current release
ships without. Each
entry needs a **specific engineering reason** that makes it
honest to ship the crate without the feature now while
acknowledging the gap. The bar:

- "Blocked on `erly-erldist` adding spawn opcodes (DFLAG_SPAWN
  follow-on release; not yet shipped)." Concrete upstream dep
  that has not yet landed.
- "Needs a benchmark we have not built; the perf-budget
  number would be guessed." Honest measurement gap.
- "Requires fuzzing infrastructure that is not yet in the
  workspace." Tooling not yet there.
- "Real-world fixture set is empty; would ship without the
  oracle the rest of the crate has." Test-discipline gap.

The bar a deferred reason does **not** clear:

- "No internal erly crate consumes this yet." That polls
  the wrong audience.
- "We will get to it in a later phase." Without a concrete
  engineering blocker, that is incompleteness, not a
  deferral. Either ship the feature (in domain, no blocker)
  or move it out of domain (and explain why).
- "Niche; v0.1 omits." If the niche-ness is real, classify
  as out-of-domain with the reasoning. If it is in-domain,
  the entry needs an engineering reason or it does not
  belong out of scope.
- "The API shape is uncertain; we need a consumer to anchor
  the design choice." This is the deadlock the toolbox exists
  to break, not a reason to defer. An incomplete crate
  attracts no consumer, and no consumer means the shape stays
  unanchored forever -- the library with one stub function
  that never grows. Pre-1.0, shape is the *cheapest* thing to
  change (no backcompat; ADR 0007 names the 1.0 trigger), so
  design uncertainty resolves to "ship the most OTP-faithful,
  most obvious shape now and refine on contact," never "wait
  for a consumer to pick it." Picking a shape and being wrong
  costs a rename later; shipping nothing costs the crate its
  reason to exist. When two shapes are genuinely defensible
  and the choice is reversible, pick the one closest to how
  OTP exposes the same thing and move on.

#### Where "no consumer yet" *is* a valid wait

The non-blockers above govern **in-domain functionality** --
the OTP / format / protocol surface the tool-builder test
covers. They do not govern **speculative ergonomics**: a
`Display` impl, a convenience iterator, a serde feature, an
adapter layer with no domain-completeness basis. There,
`simplicity.md`'s "single-user abstraction = costume, zero-user
is worse" rule holds, and "no consumer yet" is a fine reason
to wait. The line: if a third-party tool builder in this
domain would expect the capability to *exist* (tool-builder
test), it is in-domain and ships; if it is sugar layered on
an already-complete surface, it waits for a consumer to
justify its shape. Completeness of the functional surface is
never a costume.

A deferred entry is honest backlog. It tells a future
contributor (and a tool builder or service developer reading
the scope doc) that this is a known gap with a real reason,
not a deliberate cut and not a soft "maybe later."

#### Exemplars

Concrete deferred entries that pass the bar cleanly, kept here
for calibration:

- **`erly-net-kernel::nodes_info/0`.** Returns
  `{ok, [{Node, [NodeInfo]}]} | ignored` where each
  `NodeInfo` includes `{address, NetAddress}`. `NetAddress`
  is defined in `~/github/erlang/otp/lib/kernel/include/net_address.hrl`
  and the `address` field is explicitly annotated
  "`%% opaque address`" in the record definition. Decoding
  the opaque field without committed fixtures from a peer
  whose `NetAddress` shape we have observed would be
  fabrication. *Engineering reason:* OTP labels the field
  opaque; committing to a wire shape inferred from one peer
  version risks shipping a decoder that doesn't generalize.
- **`erly-supervisor::which_child/2`.** OTP-28+ only; the
  supported peer-OTP floor is 26+. *Engineering reason:*
  calling a BIF absent on the peer surfaces as a `badrpc`
  shape that varies by OTP version; shipping the wrapper
  without the multi-OTP CI lane to pin actual behaviour
  across peer versions is wrong. Unblocks when (a) the peer
  floor moves to 28+, or (b) multi-OTP CI graduates to
  mandatory.

Both are in-domain (tool builders and service developers
would expect them) and both carry a concrete engineering
blocker, not a soft
"later." Use them as templates for the shape of a new
deferral.

##### Counter-example: a deferral that did not pass the bar

`erly-fprof-blocking` initially listed `{procs, PidSpec}` as a
deferred option. The reasoning was thin: it noted that
without the option, `fprof:trace/1` defaults to tracing the
calling process -- but did not articulate an engineering
blocker preventing the option from shipping at v0.1.
Fresh-eyes review caught it. The implication was material:
the calling process under RPC is the ephemeral `rex` worker
spawned per `rpc:call`, which lives only for the duration of
the RPC and runs no application code. Without `{procs, _}`,
the v0.1 surface produces near-empty traces -- functionally
useless for the wrapper's stated purpose. The "deferred" entry
turned out to mean "I haven't built it yet," which the bar
explicitly rejects. The fix was to promote the option into
v0.1 scope before the crate's ready-status held.

The lesson: when classifying a candidate as deferred, the
engineering reason must be a *blocker*, not an absence of
work. "Needs a benchmark we have not built," "blocked on
upstream dep," "requires fuzzing infrastructure," "real-world
fixture set is empty" -- those are blockers. "I have not
written the encoder yet" is incompleteness wearing a deferral
costume.

If a candidate Out-of-scope entry is in-domain *and* has no
concrete engineering reason to defer, the right move is to
implement it before the crate ships. Pre-release is when the
gap is cheapest to close.

## The tool-builder test

For any candidate "out of scope" item, the test is:

> Would a reasonable third-party tool builder or service
> developer, writing a tool or long-running cluster-peer
> service in this crate's domain, expect to be able to do
> this?

If yes, the item is in scope by default unless there is a
concrete engineering reason it cannot be (a deferred entry
with a real reason). The internal erly roadmap does not get
a vote. (The name "tool-builder test" predates the audience
broadening; the test applies equally to service developers,
who have the same expectation of completeness.)

If no, the item is out of domain. Write the reasoning
explicitly.

Edge cases:

- *In-domain but rarely used:* Default to in scope. Rare
  in-domain features are exactly where third-party tool
  builders and service developers bounce, because they are
  specifically the cases not covered by tutorials and not
  exercised by our own roadmap.
- *In-domain but expensive to implement:* Deferred with the
  cost as the engineering reason -- but the cost has to be
  honest. "Six weeks of work we have not budgeted" is
  honest; "we did not feel like it" is not. If the cost
  genuinely makes the feature impractical for the current
  release, deferred is correct. If the cost is real but
  affordable, the right answer is to do the work before
  release.
- *In-domain but the OTP source is ambiguous:* Deferred with
  the ambiguity as the reason; capture the OTP question in
  the crate's open-questions section.

## BIF codec completeness

A sans-io codec that wraps OTP module M must include all public
BIFs of M that share the codec's I/O model (encode args, send
RPC, parse typed reply). The query/mutation split is not a
valid scope cut when both sides have the same codec shape.
Mutation BIFs (`register_name`, `join`, `put`, `start_child`,
`suspend`) are encode-parse round-trips, same as query BIFs.

Four codecs got this right and are the precedent:

- `erly-supervisor` ships `start_child`, `terminate_child`,
  `delete_child`, `restart_child`.
- `erly-sys` ships `suspend`, `resume`, `change_code`,
  `replace`, `terminate`.
- `erly-system-info` ships `system_flag`.
- `erly-code` explicitly decided mutation belongs in the codec.

Seven codecs got it wrong by routing mutation BIFs to
hypothetical `-control` siblings that do not exist, are not in
the roadmap, and have no scope docs. See the "BIF codec mutation
gap" entry in `docs/process/backlog.md` for the full list.

The only valid reason to split mutation into a separate crate is
when the mutation side has a fundamentally different architecture.
`erly-app-control` is the legitimate case: it is a Layer 8 local
host (application controller on a `NodeSubstrate`), not a
remote-RPC codec. Even there, the remote-RPC mutation BIFs
(calling `application:start/1` on a peer) still belong in the
codec, not in the host.

The recurring failure mode: an agent writes a codec for the
query subset, marks the mutation BIFs "out of domain, belongs
to `erly-X-control`," and the ghost routing target is never
questioned because the language reads as a principled cut. It
is not. If the BIF is in the same OTP module and has the same
codec shape, it belongs in the codec. If it has not been
implemented yet, the scope doc says so honestly under "Known
gaps" and the crate's `Status: ready` is in tension with the
gap.

## What this means for the release-readiness walk

ADR 0005's release-readiness checklist gets a mandatory
bullet: every *Out of scope* entry is classified. Out-of-
domain entries have a one-line reasoning. Deferred entries
have a specific engineering reason that is **not** "no
internal consumer needs it" and **not** "we will get to it
later." A scope doc that fails this walk does not clear the
ready bar; the crate is not ready.

When in doubt, the question to ask is: "if `erly-X` were the
only crate in its space and a third-party tool builder or
service developer picked it up tomorrow, would the *Out of
scope* list look principled or would it look like backlog with
a marketing veneer?" The first shape is what we are aiming
for.

## What this does not change

- **No skipped tests / fixtures / oracles.** A deferred entry
  with an honest engineering reason is still subject to the
  rest of the project's disciplines when it lands. We do not
  ship in-scope features with weaker tests to make the in-
  scope set bigger.
- **No mission creep into adjacent crates.** If a candidate
  feature really belongs in a different crate (a higher
  layer's concern, a different protocol family, a different
  responsibility), classify as out of domain and point at
  where it lives instead -- including pointing at a future
  focused crate that does not exist yet. A focused crate
  carved out for a clean responsibility is *more* in keeping
  with the toolbox shape than a feature glued onto a
  neighbour because no consumer is pushing yet.

## On adding new crates

This doc governs scope *within* a crate. Whether to *add* a
new crate is a different question and follows the same
toolbox logic. The bar is **clear shape and purpose**, not
"named external consumer waiting for it."

Tool builders and service developers rarely push us to build
crates; if a crate they need does not exist, they write their
own thing rather than wait. Treating "no consumer is asking"
as the gate would mean the toolbox only ever grows around what
we ourselves are building. That is the failure mode this
stewardship axis exists to prevent.

A new crate earns its place when it has:

- A focused, single responsibility that is genuinely separate
  from its neighbours.
- A clear notional consumer profile (the kind of tool builder
  or service developer who would reach for it), even if no
  specific external consumer has shown up yet.
- A clean boundary that does not overlap with an existing
  crate's domain.
- A scope doc that the maintainer can write before the crate
  starts (per ADR 0005).

What does not earn its place: a crate whose responsibility is
unclear, a crate that re-does something an existing crate
already covers, a crate driven by "we might need this later"
without a notional consumer profile. Those are the
shapeless-crate failure mode, distinct from the
focused-but-not-yet-consumed shape we welcome.

## Live-node adapters are toolbox primitives

Static parsers read what BEAM tools wrote; live-node adapters
trigger BEAM functionality and surface the result. Both are
toolbox primitives. The live family of crates wraps RPC calls
with typed argument shapes, typed result values, safety
guardrails (match limits, time bounds, automatic cleanup on
consumer disconnect), and BEAM-aware semantics so tool
builders and service developers writing redbug-style ad-hoc
tracers, automated profiling harnesses, observability
dashboards, cluster control planes, and long-running
cluster-peer services have building blocks rather than
hand-rolled RPC plumbing.

The shape applies at two levels:

1. **Live counterparts to static parsers.** `erly-cprof-blocking`
   triggers + collects what `erly-cprof` parses;
   `erly-trace-blocking` triggers what `erly-tracer-client` /
   `erly-trace-events` consume. The static and live crates
   share the typed result shapes; the static crate is the
   parser, the live crate is the trigger + collect harness.

2. **Runtime-only queries.** State that has no on-disk shape:
   `process_info/2`, `erlang:system_info/1`, `pg`, `global`,
   `net_kernel`, supervisor trees, `application` runtime
   state, `persistent_term`. The live crate is the only home
   for these.

Phase 9.5 of the roadmap names the current candidate set.

### Drift: "deferred until a consumer surfaces" language

The reclassification sweep ran: scope docs that said "deferred
until a consumer surfaces" for control / runner adapter shapes
(e.g. `erly-cprof::erly-cprof-control`,
`erly-eprof::erly-eprof-control`) have been updated to
`candidate`. Under the toolbox philosophy these are candidates,
not "waiting on a consumer." The `candidate` status tier is now
the correct classification for deferred-but-viable live-adapter
shapes.

## When the bar gets contested

The tool-builder test is judgement, and judgement is litigable.
Scope-doc reviews and release-readiness walks are where the
judgement gets made explicitly rather than smuggled through.
If a scope decision is genuinely contested, the conversation
belongs in the scope doc's review, not in a follow-up PR
after the crate ships marked ready.
