# erly - agent bootstrap

## What this project is

`erly` is a **production-grade Rust toolbox of BEAM/OTP/Erlang/
Elixir/Gleam primitives.** Format parsers (BEAM, ETF, crashdump,
DETS, disk_log, ETS snapshot, cover, fprof, eprof), identity
types (atoms, modules, terms, type lattice), protocol state
machines (distribution, EPMD, cluster strategies, dist pools),
node and cluster participation, OTP-equivalent libraries
(genserver, supervisor, application runtime), BIF wrappers,
profiler clients, and tracing primitives. Suitable for any
BEAM-adjacent Rust tool or runtime.

The intent is a toolbox: small, focused crates that compose
cleanly, each ready to be reached for in production-like
scenarios. The same foundation crates underpin a short-lived
batch tool and a long-running Rust-side OTP-connected service;
the toolbox does not assume one shape over the other. Identity
types flow without conversion noise; foundations do not impose
runtime or framework choices on consumers; layered architecture
is enforced.

## To make progress on erly right now

After this file, read `docs/process/bootstrap.md` for current-
state orientation: project posture, the foundation-buildout
state, environment prerequisites, and pointers into the rest of
the doc tree. Then `docs/process/loop.md` for the working loop
(question-driven reflection, routing to durable destinations) and
`docs/process/plan.md` for the current *Now* item. The loop and
plan target tight length budgets so they get read end-to-end.

Crates target distinct concerns:

- BEAM file formats: IFF containers, ETF (external term format),
  chunk readers (`Dbgi`, `AtU8`, `ExpT`, ...).
- Cross-language identity: atoms, module references, terms,
  type lattice.
- Project-layout introspection: Mix, rebar3, Gleam.
- Source trees: tree-sitter + rowan per language.
- Erlang distribution protocol and cluster introspection.
- OTP-equivalent libraries: genserver, supervisor, application
  runtime, behaviours.
- BIF wrappers and node-side primitives: rpc, code, pg, global,
  sys, system_info, process_info, file, io.
- Profiling and tracing clients: cprof, eprof, fprof, msacc,
  trace, ttb, tracer-client.

## Stewardship

Direction, trust model, goals, and explicit non-goals are
captured in `docs/stewardship/`. That directory is the authority
on what work the project takes on and what it declines. The
summary below is enough for routine work; pull the relevant doc
when an axis is in play. Use `docs/stewardship/triage.md` as the
routing tool when the answer is not self-evident. Specific
"someone might ask about this exact thing" callouts live in
`docs/by-design.md`.

Pre-1.0: no backcompat, right design wins, dead variants get
deleted. Post-1.0: stability obligations begin (Hyrum's Law); ADR
0007 specifies the contract and trigger. Erlang is the canonical
reference when the type lattice or atom semantics are contested
across languages; Erlang / Elixir / Gleam asymmetries are
deliberate, not accidents to remove. Minimum supported BEAM-side
toolchain is pinned in `mise.toml`.

### Disciplines (non-negotiable)

Layered architecture enforced by `cargo xtask check-layers`
(same-layer DAGs allowed per ADR 0009; upward deps rejected);
sans-io for foundation, protocol, and capability codec crates
(ADR 0002, re-narrowed by ADR 0028 -- no tokio / async-std at
those tiers); salsa is opt-in via `<base>-salsa`
adapter crates (ADR 0003); identity types live once in
`erly-symbols` (ADR 0004); per-crate scope doc required before
dependents (ADR 0005); all crates use the `erly-` prefix (ADR
0006); real fixtures (committed BEAM bytes / ETF captures / dist
recordings); differential testing against OTP for format and
protocol crates (ADR 0008, not optional); no fabrication --
verify against OTP source, RFCs, or actual code.

### Goals

Composable toolbox feel (small focused crates, identity types
flow without conversion noise); toolbox-grade completeness per
declared scope (each crate covers what a third-party tool builder
in its domain would expect, not just what the next erly crate on
the roadmap needs); production-safety per declared scope; per-
crate performance budget, measured (cold-path "don't be
embarrassing" is acceptable when named); correctness via real
fixtures + round-trip properties + differential against OTP;
sans-io foundations; identity types defined once; layered
architecture enforced; ecosystem citizenship (file OTP issues
upstream, cite source as authority, no silent OTP-version drift).

### Non-goals (declined, not deprioritized)

Backcompat before 1.0; API stability hardening pre-1.0 (single
1.0 sweep); crates.io publication before a real second consumer;
universal OTP API surface coverage; async runtime adoption in
foundation or protocol crates; DoS-proofness or adversarial-input
hardening; coverage targets as a metric; refactoring without a
forcing function; defending against speculative deployment shapes
(multi-tenant analysis services, browser-grade isolation, CI-
sandboxed adversarial BEAMs); shelling out to Erlang for
analysis; consuming Dialyzer PLTs as input; matching Dialyzer
behaviour byte-for-byte; **shapeless new crates** (unclear
responsibility, overlap with existing crate, no articulable
consumer profile -- distinct from focused-but-not-yet-consumed
new crates, which are welcome).

### Scope and completeness

The load-bearing erly-specific axis. **Every release we cut
is complete and fit for production use within its declared
domain** -- not "v0.1 partial, more in v0.2." Version numbers
are bookkeeping, not stages. Each crate's *Out of scope*
section classifies entries as **out-of-domain** (permanent,
principled) or **deferred** (engineering-bounded with concrete
reasons). "No internal erly crate consumes this yet" is
**not** a sufficient reason to leave an in-domain feature out
of a release; that polls the wrong audience. "We will get to
it later" is also **not** sufficient; without an engineering
blocker, do the work before the crate ships ready. "The API
shape is uncertain / we need a consumer to anchor the design"
is the same costume in a different cut and is **not** a
blocker: pre-1.0, shape is the cheapest thing to change, so
uncertainty resolves to shipping the most OTP-faithful obvious
shape now, not waiting for a consumer that an incomplete crate
will never attract. "No consumer yet" stays valid only for
speculative ergonomics (a `Display` impl, convenience sugar on
an already-complete surface), never for in-domain
functionality. The bar is the **tool-builder test**: would a reasonable third-party tool
builder writing a tool in this crate's domain expect this? If
yes, in scope unless there is a real engineering blocker. The
toolbox grows by adding focused crates with clear shape and
purpose, not by waiting for named external consumers (tool
builders rarely push us; they write their own thing if a crate
they need does not exist). The `-sync` and `-salsa` adapter
crates are the canonical example of "split out so each stays
focused" rather than "wait for a consumer to ask." See
`docs/stewardship/scope-and-completeness.md`.

### Trust model

Per-crate-tier. Format crates trust user-supplied bytes from the
user's own toolchain -- caps fail clean on corrupt input but are
not tuned to defeat attackers. Protocol crates trust
authenticated peers (cookie-based) for protocol claims about
identity and framing -- decode errors surface as typed errors,
not panics. Adapter crates inherit their underlying protocol's
trust model. Analysis crates trust their inputs (validated at
the format-crate boundary). Application crates make their own
trust decisions per deployment shape. Same-access caveat: user
attacking themselves is out of scope. See
`docs/stewardship/trust-model.md`.

### Resilience

Things-go-wrong axis, not adversary axis. Errors are values at
format and protocol boundaries; state machines stay in defined
states across malformed inputs; hard caps as correctness bounds
(not security limits, not performance targets); foundation
crates do not log -- they return data. Fail fast on framework-
level invariant violations (layer-rule violations, identity-type
misuse that cannot occur by construction); degrade gracefully on
user-facing input. `unwrap` after a length guard is fine;
`unwrap` on user-supplied input is never. See
`docs/stewardship/resilience.md`.

### Performance

Per-crate budget declared in scope doc -- workload, budget,
benchmarks. "Don't be embarrassing" valid for cold paths if
named. Lightweight = baseline, not optimization-after-fact;
don't do unnecessary work in the first place; cost compounds.
Worth doing without a benchmark (readability preserved or
improved): consolidate redundant work, right data structure,
avoid clear unnecessary clone. Need a benchmark first
(readability cost real): clever encoding (smallvec, custom
interner), big-O without realistic N, optimization on idle paths.
See `docs/stewardship/performance-bar.md`.

### Test discipline

Real fixtures are the spine: format and protocol tests use
committed BEAM bytes / ETF captures / dist recordings,
regenerated via `cargo xtask gen-<crate>-oracle` /
`gen-fixtures` against the `mise.toml`-pinned BEAM toolchain.
Constructed-input tests are for unit-level invariants the real
fixtures do not exercise. Differential oracle (ADR 0008) for any
crate touching a format or protocol -- not optional, not
substitutable by property tests against our own model. Round-
trip property tests for any encode/decode pair. Fuzzing for
parsers (deferral with explicit engineering reason allowed). Tests
as documentation; slow tests = slow code; failing test before
fix. See `docs/stewardship/test-discipline.md`.

### Substrate conformance

`NodeSubstrate` implementors (`erly-node-blocking`,
`erly-node-tokio`, DREAM post-v0.5) hand-roll OTP process
semantics independently. The cross-substrate conformance battery
in `erly-node-substrate-conformance::run_all` is the executable
spec; every implementor passes `run_all` from its
`tests/conformance.rs`. Battery scenarios pin OTP-correct values
(not cross-substrate agreement), so a shared bug fails the
battery too -- not only a divergence. See
`docs/stewardship/substrate-conformance.md`.

### Simplicity

Clarity = constraint, not aspiration. Reader-cost compounds.
Readability wins ties. Abstraction earns its place: 3 similar
lines > premature abstraction; 3rd use earns consideration not
commitment; single-user abstraction = costume; "we might need
this someday" = reason not to extract. Layer cuts are
load-bearing; the layer rule fighting you is signal that a dep
needs to move (not that xtask needs an exception). Identity
types live once in `erly-symbols`; forks of identity types are
rejected. Local complexity > global complexity; cohesion across
file > brevity of any one file. Functional flavor: pure where
possible, immutable preferred, sum types over flag-state-
machines, errors-as-values, `panic!` only for invariant
violations. Dead variants and unused fields deleted pre-1.0.
See `docs/stewardship/simplicity.md`.

### Ecosystem citizenship

File OTP issues upstream when differential testing surfaces
ambiguities or doc gaps. Cite OTP source as authority (local
`~/github/erlang/otp/` and published OTP docs); no fabrication
from memory or training data. Stay compatible with what tools
expect (no "erly-flavoured" variants of canonical formats). No
silent OTP-version drift -- supported range is named in scope
docs and bumped deliberately with regenerated fixtures. See
`docs/stewardship/ecosystem-citizenship.md`.

### Common shapes -> outcomes

- "Add tokio / async-std to a foundation, protocol, or
  capability codec crate" -> decline; sans-io stays at those
  tiers. ADR 0002 (re-narrowed by ADR 0028).
- "Add tokio at the I/O adapter, pool, client, or node tier"
  -> permitted. ADR 0028 makes tokio first-class above the
  protocol tier.
- "Add salsa to a foundation crate" -> decline; adapter crate.
  ADR 0003.
- "Define another atom / module / term type" -> decline; update
  `erly-symbols`. ADR 0004.
- "Ship a crate without a scope doc" -> decline. ADR 0005.
- "Drop the `erly-` prefix" -> decline. ADR 0006.
- "Skip the differential oracle, property tests cover it"
  -> decline for format / protocol crates. ADR 0008.
- "Capability crate decision" -> ship the triplet (codec +
  `-blocking` + `-tokio`) per ADR 0029. Codec is sans-io;
  clients are runtime-specific.
- "Local protocol participation (we host the protocol; peers
  call us)" -> goes in a `-host` crate per ADR 0031, not in
  `erly-node-blocking`. Host crates are layer 8.
- "Naming a new crate" -> `erly-<capability>` for sans-io,
  `erly-<capability>-blocking` for sync runtime,
  `erly-<capability>-tokio` for async runtime,
  `erly-<capability>-host-{blocking,tokio}` for hosts.
  Per ADR 0032.
- "Build a `erly-X-tokio` against an unstable Node API"
  -> `erly-node-tokio` is `ready (v0.1)` and the host-tier-1
  crates have shipped; build `-tokio` capability clients against
  the stable Node API surface per ADR 0028.
- "Add the `-blocking` client entry point `connect()` to a
  sans-io BIF codec crate" -> decline; the codec and the
  `-blocking` client live in separate crates per ADR 0017.
  (Applies to phase-9.5 BIF-query wrapper pairs; lifecycle-
  oriented `-blocking` crates like `erly-trace-blocking` stay
  single-crate.)
- "This out-of-scope item is just because no erly crate
  consumes it" -> wrong reason; run the tool-builder test.
- "Defer this in-domain feature until a consumer anchors the
  API shape" -> wrong reason; pre-1.0 shape is cheap to change,
  so ship the most OTP-faithful obvious shape now and refine on
  contact. Waiting deadlocks adoption.
- "Add a new crate without a named external consumer"
  -> welcome if it has clear shape and purpose; declined only
  if shapeless or overlapping.
- "Add `#[non_exhaustive]` / API hardening pre-1.0" -> decline;
  1.0 sweep.
- "Harden against malicious BEAM" -> decline; trust model.
- "This is O(n) on a hot path" -> need realistic N + profile.
- "Split this large module" -> need forcing function.
- "Match Dialyzer behaviour byte-for-byte" -> decline.
- "Position erly as a Dialyzer competitor"
  -> decline; we serve tool builders, we are not an analyser.
- "Bump a crate to ready without walking the release-readiness
  checklist" -> decline; ADR 0005 mandates it for every
  release, not just the first.
- Novel question that doesn't map -> research, form a judgment,
  and proceed. Document the reasoning in the relevant design doc
  or plan. Only escalate to the maintainer when the question has
  material consequences beyond the current crate's scope and
  cannot be reasonably reversed later.

## Reading order for an agent

For execution (most sessions):

1. This file end-to-end.
2. `docs/process/bootstrap.md` -> current-state orientation for a
   fresh agent: project posture, the foundation-buildout state,
   environment prerequisites, and pointers into the rest of the
   doc tree.
3. `docs/process/loop.md` -> the working loop. Then
   `docs/process/plan.md` for the current *Now* item.
4. The scope doc for the crate you are touching:
   `docs/crates/<name>.md`.

For deeper orientation (when designing or evaluating proposals):

5. `docs/stewardship/README.md` -> index, then the relevant axis
   doc(s). `triage.md` is the routing tool when an answer is not
   self-evident.
6. `docs/by-design.md` for specific callouts.
7. `docs/decisions/README.md` -> ADR index (canonical; see it
   for the full list), then any ADRs touching the area you are
   working on. Key decisions by number:
   0008 is the differential-testing / oracle discipline;
   0009 amends ADR 0001's sibling clause to allow same-layer
   DAGs; 0010 amends ADR 0008 with the view-crate
   oracle-inheritance criterion; 0011 amends ADR 0004 with the
   consolidation-sweep enumeration discipline; 0012 amends
   ADR 0004 to accept creation=0 in identity types; 0013
   adopts `md-5` (workspace) plus the selection rule for SHA
   / blake3 when they surface; 0014 adopts the optional-`serde`-
   feature pattern with `try_from`-validating deserialize for
   identity types; 0015 ratifies deferred-with-trigger
   benchmarks at v0.1; 0016 amends ADR 0008 with the adapter-
   crate oracle carve-out; 0017 mandates the phase-9.5 BIF-
   wrapper sans-io / -live split; 0018 standardises the
   `probe()` convention for file-reading crates so format
   detection is cheap and unambiguous; 0019 establishes the
   canonical MFA identity type in erly-symbols (consolidation
   sweep under ADR 0011); 0020 adopts streaming resync iterators
   for binary-framed trace crates; 0021 establishes
   `erly-dialect` as the consolidated language-dialect
   rendering crate; 0022 splits client-style crate constructors
   into standalone (fabricated identity) vs Node-bound (real pid
   from `erly-node-blocking`); 0023 establishes the consumer-
   controlled deferred-reply principle (erly-node-blocking owns no
   executor; consumers compose with whatever runtime / thread pool
   they already use); the original `SpawnHandler`/`NodeReplyHandle`
   mechanism was superseded by ADR 0035's event model -- the
   principle stands, the surface changed; 0024 closes
   ADR 0017's deferred multi-family question by establishing
   `with_node(&Node)` as the canonical multi-family adapter-
   sharing entry point on phase-9.5 `-blocking` clients, with
   `connect` for standalone and `with_adapter` for non-default
   transports (TLS, bespoke); 0025 amends ADR 0024 by hosting
   the Node-bound constructor on `erly-node-blocking` as
   `Node::start_X` (the layer rule blocks client-crate
   ownership of `with_node(&Node, ...)`; sibling adapter
   crates per family fail the shapeless-new-crates non-goal);
   0026 gives `DistEvent::Closed` an OTP-`nodedown_reason`-
   faithful `NodeDownReason` payload (`ConnectionClosed` /
   `NetTickTimeout` / `SendNetTickFailed`), derived at
   `signal_closed_or_err` and mapped onto the pool's
   `PeerDownReason`; scoped to not collapse `DistBlockingError`
   variants nor thread through `erly-rpc` to `-live` `NodeDown`.
   0027 establishes `erly-types` as a sans-io, salsa-free arena
   BDD-manager set-theoretic type lattice (`Type` = `Copy` u32
   index into an explicit interior-mutable `TypeCtx`; ops as free
   functions; identity from `erly-symbols`; stdlib signatures
   split into `erly-types-stdlib`; lattice-law proptests, not an
   ADR-0008 oracle).
   ADRs 0028 through 0032 cover the concurrency direction:
   0028 tokio adoption strategy; 0029 capability crate triplet
   (codec + sync + async clients); 0030 blocking pool design
   (adapter waker + thread-per-peer); 0031 host crates for
   local protocol participation; 0032 naming convention.
   0033 sets MSRV to 1.85 for edition 2024 (amended to 1.88 for
   let-chain support); 0034 establishes the `NodeSubstrate` seam
   as the abstraction between host-logic `-core` crates and
   concrete runtimes (blocking / tokio / DREAM); 0035 establishes
   the inbound spawn-request seam -- `SPAWN_REQUEST` becomes a
   driver-fed `SubstrateEvent`; `SpawnHandler` / `SpawnDecision`
   removed; 0036 amends ADR 0008 for host
   crates (parallel to ADR 0010 for view crates and ADR 0016 for
   adapter crates): a `-host-{blocking,tokio}` pair that is a thin
   bridge over a tested `-core` crate does not need its own differential oracle.
8. `docs/design/00-overview.md` -> ecosystem vision, planned
   tiers; includes the future generic-vs-analysis split
   direction (generic BEAM building blocks vs analysis-
   specific machinery).
9. `docs/design/01-architecture.md` -> crate map and dataflow;
   leads with the node-shape spectrum (initiator-only client,
   hidden cluster member, visible real node) that the
   foundation crates compose into.
10. `docs/design/02-roadmap.md` -> per-crate sequence and scope.
11. `docs/design/03-axes-of-growth.md` -> framework for evaluating
    proposed crates.
12. `docs/design/06-concurrency-direction.md` -- the master
    concurrency strategy. Read after 01-architecture.md to
    understand the runtime-axis tiering (sans-io / blocking /
    tokio) that crosses the existing layer-axis tiering.
    `docs/design/07-concurrency-patterns.md` -- patterns for
    consumers (8 patterns; decision tree from "what do you need").
    `docs/design/08-cluster-member-walkthrough.md` -- end-to-end
    example of building a Rust-side BEAM cluster member.
    `docs/design/glossary.md` -- concurrency-specific term
    definitions.
13. `git log --oneline -50` -> recent activity.

## Re-grounding

Context fades during long sessions or after compaction. When you
catch yourself unsure about a type signature, a convention, or
why a decision was made, re-read the relevant doc rather than
guessing. Use the reading order above, focused on the active
crate's scope doc and the specific design doc or source file you
are about to touch. A few seconds of re-reading prevents
expensive mistakes.

## Common pitfalls

- **Adding salsa to a foundation crate.** Salsa is opt-in via
  adapter crates. Foundation crates are pure data + parsers.
- **Adding tokio / async-std to a foundation or protocol crate.**
  Banned in those tiers; runtime choice belongs to the
  application.
- **Defining a parallel atom / module / term type.** Identity
  types live in `erly-symbols`. If yours does not fit, update
  `erly-symbols`.
- **Redefining the blocking `Adapter` trait per crate.** The
  trait is canonical at `erly-erldist` (sans-io tier) next to
  the `DistMessage` / `DistEvent` types it returns. Concrete
  impls live in `erly-erldist-blocking::DistConnection`
  (plaintext) and `erly-erldist-tls-blocking::TlsDistConnection`
  (TLS). New phase-9.5 wrappers should
  `pub use erly_erldist::Adapter;` rather than redefining the
  same shape locally.
- **Putting a runtime-specific surface (blocking or tokio) into
  a sans-io codec crate.** Per ADR 0029 (broadening ADR 0017),
  every capability ships as three crates: sans-io codec,
  `-blocking` client, `-tokio` client. The codec stays
  runtime-neutral; runtime-specific code lives in the client
  crates. Same discipline applies to the host crates:
  `erly-X-host-{blocking,tokio}` crates exist; the sans-io
  hosting machinery (if any) lives in `erly-X` or
  `erly-X-host` (without runtime suffix), used by both.
- **Duplicating the `RecordingAdapter` test-mock pattern.** The
  shared mock lives at `erly_otp_harness::mock::MockAdapter`
  behind `features = ["mock"]`. New phase-9.5 wrappers depend
  on it from day one for their lifecycle / reply-unwrapping
  unit tests. Only keep a local adapter if the test exercises a
  failure shape (`send_error`, `fail_send`) the harness does
  not yet model -- at which point `MockAdapter::failing()`
  earns its place.
- **Stringifying a typed error into `io::Error` to make it fit
  a too-narrow slot.** `io::Error::other(e.to_string())` and
  `io::Error::new(kind, e.to_string())` flatten the typed source
  into bytes; the source chain breaks and consumers cannot
  downcast. If a wrapping error type cannot hold the typed inner,
  the wrapping type is the wrong shape -- widen it (`Box<dyn
  Error + Send + Sync + 'static>` for open-extension-trait
  crates, a new typed variant for closed adapters) rather than
  collapse the identity. Synthesising a fresh `io::Error` from a
  static string for an unreachable fallback (`Arc::try_unwrap`
  fallback, etc.) is fine -- the pattern this catches is the
  real typed error being stringified to bridge a type mismatch.
  See `docs/stewardship/resilience.md`.
- **Coercing malformed input at a format boundary.** Decoders
  fail loud on unexpected shapes. Never reach for
  debug-stringify, "fallback to unknown," atom synthesis from a
  malformed value, or any pattern that fabricates a typed value
  from an untyped one to "keep going." If the wire shape is not
  what the decoder expects, surface a typed error (`DecodeX`,
  `UnexpectedReply`, etc.) carrying a `TermDescription` for
  diagnostic. The argument "this can't actually happen given
  what OTP sends today" is irrelevant -- the cost of being
  wrong if OTP changes is silent fabricated data; the cost of
  being right is a typed error. See
  `docs/stewardship/resilience.md`.
- **Treating a self-flag as a reviewer's problem.** If during
  implementation you write a comment like "this is defensive
  for an unlikely shape," "might be wrong but probably fine,"
  or "reserved for future use" -- and you cannot justify the
  decision against the relevant stewardship doc -- resolve it
  *before* commit, not after. The self-flag is the signal that
  you already disagree with what you wrote. Pushing it to the
  fresh-eyes reviewer is real cost (the reviewer has to
  reconstruct the same reasoning you abandoned) and the loop's
  self-review step (loop.md Q2 / Q3) exists precisely to catch
  these before they reach review.
- **Defining a local `TermDescription` in a new phase-9.5 BIF
  codec crate.** The canonical type lives in `erly-etf`; new
  BIF-wrapper codec crates do `pub use erly_etf::TermDescription;`
  in their `error.rs`. The older `erly-erl-ast` and
  `erly-cluster` local types are domain-specific and predate
  the consolidation -- they stay. The recurring pitfall is
  newly-built phase-9.5 codecs reintroducing a six-variant
  local copy because the buildout template's `error.rs` is
  read selectively; check `erly-supervisor` for the canonical
  idiom before shipping a sibling.
- **Forgetting to re-export `TermDescription` in a phase-9.5
  CLIENT crate's `error.rs`.** Distinct from the previous pitfall
  (which is about codec crates): a *client* crate (`-blocking` or
  `-tokio`) that carries `UnexpectedReply { term: TermDescription }`
  (or any error variant where `TermDescription` appears as a public
  field) must `pub use erly_etf::TermDescription;` at the crate
  root so consumers pattern-matching the variant can name the type
  without adding `erly-etf` as a direct dep. The
  erly-anchor-tokio fresh-eyes review (2026-06) caught the gap;
  a workspace-wide sweep then found 13 sibling crates with the
  same hole (6 tokio, 7 blocking). Pattern: when widening a
  variant to carry `TermDescription`, the same commit adds the
  `pub use` re-export. Check `erly-supervisor-blocking` /
  `erly-supervisor-tokio` for the canonical idiom.
- **Hand-rolling `expect_*` / `decode_string` helpers in a new
  phase-9.5 BIF-codec crate.** The canonical set lives in
  `erly-etf`: `expect_atom`, `expect_bool`, `expect_nonneg_integer`,
  `expect_list_ref`, `expect_tuple_ref`, `expect_pid`, and
  `decode_string`. Each returns `Result<T, TermDescription>`;
  call sites `.map_err(|got| MyError::DecodeX { call, key, got })` to
  produce the crate-local error. Same discipline as the
  `TermDescription` and `MockAdapter` pitfalls above: import from the
  canonical location, do not copy.
- **Skipping `is_badrpc` detection in a new phase-9.5 BIF codec
  crate's `parse_*_reply`.** Every `parse_*_reply` must call
  `erly_rpc::is_badrpc(&reply)` BEFORE pattern-matching on the
  success shape; on hit, surface
  `Err(MyError::BadRpc { call, reason: Box::new(reason.clone()) })`.
  The codec's error enum must carry
  `BadRpc { call: &'static str, reason: Box<Term> }`. Without this,
  a remote crash (system_limit on spawn, code_server crash, node going
  down mid-call) surfaces as either `Ok(Term)` (silent fabrication) or
  `UnexpectedReply` (typed source discarded). The `is_badrpc` helper
  now lives at `erly-rpc` (lifted from `erly-cluster`). The
  `{badrpc, Reason}` envelope is generated by OTP's `rpc:call/4` at
  `rpc.erl::execute_call/3` lines 306-323 and
  `rpcify_exception/1` lines 540-563 in
  `~/github/erlang/otp/lib/kernel/src/rpc.erl`. Check
  `erly-supervisor`'s `error.rs` and `decoding.rs` for the canonical
  idiom; tests live in `erly-supervisor/tests/decoding.rs` in the
  "BadRpc detection" section.
- **Declaring "complete" without a scope doc.** Without a written
  scope, "complete" is a vibe.
- **Treating "out of scope" as code for "no internal consumer
  yet."** Run the tool-builder test in
  `docs/stewardship/scope-and-completeness.md`. Out-of-domain
  and deferred (with engineering reason) entries each need
  their own kind of reasoning; "we don't need it yet" and "we
  will get to it later" are not valid for either.
- **Writing a parser without round-trip property tests.** Format
  and protocol crates round-trip or they don't ship.
- **Treating "no obvious footguns" as enforceable by tooling.**
  It is a mindset. The only enforced gate is the layer rule.
- **Treating Erlang / Elixir / Gleam as symmetric peers.** They
  are not. Erlang is the canonical reference; Elixir compiles
  to Erlang abstract format; Gleam compiles to Erlang source
  plus JS. Asymmetric depth in our analyses and types is by
  design.
- **Bumping a crate to 1.0 without the contract.** Post-1.0
  means strict semver and Hyrum's Law. See ADR 0007.
- **Skipping the chunk-boundary code review on items that feel
  routine.** The discipline does not have a routine exception.
  Loop step 5 question 9 forces the question every commit; if
  you skip, the documented reason has to be written down, not
  inferred.
- **Treating "defensive belt-and-suspenders" state as load-
  bearing without checking the consumer's safety arm.** The
  recurring shape: state X is "kept around just to catch
  late/duplicate/cancelled signal Y", but the consuming code
  already has a defensive `None` / no-match arm that handles
  Y safely. X then accumulates memory cost for nothing -- a
  latent leak class with no behavioural fault. Before keeping
  state for a "could happen" case, check whether the consumer
  already handles the absence-of-state branch cleanly; if it
  does, dropping the defensive state is correct (the rpc
  `Cancelled` tombstone removal was the canonical instance).
  Pair with the existing "self-flag is a reviewer's problem"
  pitfall: a comment like "defensive entry, safe to remove if
  the consumer ever needs it" is itself the signal.
- **Widening a public-surface variant or field without syncing
  the scope-doc enum/struct block.** When a fix widens an error
  variant (`SendNetTickFailed` -> carries a typed source), adds
  a struct field, or otherwise edits a public type's shape, the
  scope doc's corresponding enum / type block is part of the
  change set -- not a follow-up commit. `cargo xtask
  check-scope-docs` catches *error-table* drift but not
  general enum / struct drift. The recurring pattern is an
  audit-fix subagent shipping the code change without the scope-
  doc sync; the next audit then finds a "scope doc claims X, code
  has Y" drift that wasn't there a week earlier. Brief subagents
  to update the scope doc block in the same commit; PM-side, grep
  the diff against `docs/crates/<crate>.md` before approving.
- **Bumping a scope-doc Status to `ready` without walking the
  release-readiness checklist.** ADR 0005 mandates the walk for
  every release, not just the first. DoD bullets quietly
  missing, scope-doc claims that don't match the public API,
  stale Performance-budget framing, and unclassified Out-of-
  scope entries have all shipped together in the past. Every
  release is held to the same ready bar -- complete and fit
  for production use within its declared domain.
- **Adding a format or protocol crate without an bridge over a tested `-core` crate does not need its own differential oracle.**
  Property tests against our own model cannot catch
  implementation bias. Oracle-backed differential tests are the
  discipline. ADR 0008 is the pattern; not optional.
- **Naming commit SHAs in durable docs.** Pre-public rebase,
  commit signing, and rebase merges all rewrite history; SHAs
  in scope docs, ADRs, plan.md, by-design, stewardship docs,
  AGENTS.md, and memory files rot the moment a rebase lands.
  Reference work by what it did ("the cluster-consolidation
  chunk 1," "the ADR-0017 sans-io / -live split"), not by its
  current SHA. Commit message bodies are exempt -- those rebase
  with the work.
- **Treating `erly-node-tokio` as a port of `erly-node-blocking`.**
  It is a rewrite. The blocking node holds state in
  `Rc<RefCell<NodeCore>>` (it is `!Send` by design). The tokio
  sibling requires a different ownership model. The choice was
  made: `Arc<tokio::sync::Mutex<NodeCore>>` -- straight ownership
  translation with a per-drive-loop lock acquire. The actor
  pattern was considered and declined. `erly-node-tokio` shipped
  as Status: ready (v0.1). Detail in ADR 0028.
- **Mistaking state-safe for promptly-cancellable in async APIs.**
  Every async public API in the workspace is cancellation-state-
  safe: dropping the future leaves the pool / RPC / adapter
  state consistent. But promptly cancellable is NOT always
  guaranteed: a closure running on the worker task does not
  observe the caller's drop until an inter-operation checkpoint.
  See `06-concurrency-direction.md` cancellation section for the
  mechanism.
- **Referencing `-live` crates by their pre-rename names.**
  The naming convention (ADR 0032) renames every `-live` crate
  to `-blocking`. When writing new code or docs, use the
  post-rename names. Memory entries about pre-rename names
  rot; check `crates/` directly.
- **`Ok(()) | Err(_) if condition` in a match arm silently swallows
  real errors.** In Rust, a guard (`if condition`) applies to the
  *entire* `|`-joined pattern, so `Ok(()) | Err(_) if timeout` means
  "match Ok OR any Err, and only proceed if timeout". A real I/O error
  (broken pipe, connection reset) is therefore caught and converted to
  Timeout. The fix is a separate arm: `Ok(()) if condition =>` for
  the success-plus-deadline path; `Err(e) if is_timeout_error(&e) =>`
  for the OS-level timeout. Review all `|`-joined match arms that
  include an `Err(_)` pattern and a guard -- each one is a potential
  silent error swallow. This pattern recurs in subagent-generated I/O
  loop code.

- **Parallel subagent commits sweeping up other agents' staged files.**
  When dispatching N sonnet subagents in parallel on the same worktree,
  each is briefed to "stage only paths X, Y" via `git add X Y`. But
  `git commit -m "..."` (no `-a`) commits *all* staged files in the
  index -- not just the ones that agent staged. If agent A finishes
  `git add` and then agent B runs `git commit` before A commits, B's
  commit sweeps A's staged files into B's commit (wrong attribution,
  ride-along diffs). Saw this three times in the 2026-06 weak-deferral
  and tokio-readiness sweeps. **Brief subagents to run
  `git diff --cached --name-only` after `git add` and verify the
  staged set matches the expected paths; if extra files appear, reset
  them with `git reset HEAD <path>` before commit.** Per-commit
  attribution is then correct even under parallel dispatch.

- **Subagent-fabricated OTP source line citations rot fast.** The
  2026-06 weak-deferral sweep landed a `supervisor.erl lines 1023-1047`
  citation that actually pointed at `do_start_child_i`; the real
  `check_childspec/2` clauses sit at lines 2136-2154. Same shape
  surfaced in a fresh-eyes review of MockAdapter mode 3
  (`message.rs:142-149` cited; actual at 143-151). Subagents draft
  citations from context rather than grep-verifying. **Brief
  subagents to grep the cited symbol in the cited file before
  writing the line number** (`grep -n '^check_childspec(' ~/github/erlang/otp/...`).
  Existing fabrication-axis check in `docs/process/periodic-audit.md`
  (axis 7) catches *file-name* fabrication but not line-number drift;
  this is a per-brief-instruction safeguard, not a sweep target.

- **`git worktree remove --force` deletes the branch ref before
  you can `ff-merge`.** Routine cleanup pattern: agent ships work
  in a worktree, PM runs `git merge --ff-only wt/X`. If the main
  worktree has any uncommitted change (`Cargo.lock` is the recurring
  one, from running `cargo build` during inspection), the merge
  aborts -- but the immediately-following
  `git worktree remove --force` deletes both the directory AND the
  branch ref, taking the unmerged commits with it. The commits are
  recoverable via `git fsck --lost-found` + `git branch <name>
  <sha>` then ff-merge, but the recovery window is short. **Stage
  / stash / commit the main-worktree dirty change FIRST, then
  ff-merge, then `git worktree remove --force`.** A guard pattern:
  `git status --short` immediately before `git merge --ff-only`,
  refuse to proceed if non-empty. Surfaced in the 2026-06 variant-
  named-atom sweep.

- **Subagent worktree-isolation branches from session-start HEAD,
  not live main.** When a subagent runs in a worktree created
  before another chunk merged, its branch base is stale. Routine
  `git rebase main` inside the worktree before ff-merge resolves
  it; the operation is fast (rebase finds the latest base) and
  works for the long-lived merge cadence this project uses. The
  symptom otherwise is `fatal: Not possible to fast-forward,
  aborting.` Surfaced repeatedly in the 2026-06 sweep when several
  worktrees were dispatched in sequence; each later worktree's base
  was already stale by the time it landed.

- **Regex-based code sweeps over `\bX(` corrupt builder methods
  and string literals.** A sweep replacing `atom(s)` -> `Atom::known(s)`
  via `\batom\(` also hits `gleam().atom(s)` (builder method call)
  and `"atom()"` in doc-comment Erlang source examples / spec
  renderer output. The subagent surfaced this on the 2026-06
  variant-name sweep and reverted manually, but the cost was real
  (~12 files needed re-edit). **For mechanical regex sweeps over
  identifier-shaped tokens, brief subagents to grep first for the
  pattern's collision modes (`\.<identifier>\(`, `"<identifier>(`,
  `\b<identifier>` inside `///` doc-comment Erlang blocks) and
  enumerate every false-positive site before running the sweep.**
  AST-based rewrite would dodge the class entirely but is rarely
  worth the setup cost for a one-off sweep.

- **Environment cgroup `pids.max` ceiling masquerades as preflight
  flakiness.** When the test environment's per-user / per-cgroup pid
  ceiling is tight (we saw 4096 in this environment), parallel BEAM
  spawns during `just preflight` hit `EAGAIN` on
  fork/exec and the workspace nextest stage logs `execfail` /
  `Resource temporarily unavailable (os error 11)`. `cargo doc`'s
  rustdoc threadpool panics with the same root cause (`threadpool::
  spawn_in_pool`'s internal `unwrap`). Mitigations during a session:
  `pkill -9 epmd; pkill -9 beam` between preflights, plus
  `CARGO_BUILD_JOBS=4 NEXTEST_TEST_THREADS=4 just preflight`. The
  permanent fix is the `erly-test-epmd` workspace-coordinator
  backlog item, which collapses the per-binary EPMD spawn count
  from `O(M binaries)` to `O(1)`. Note the symptom is *not* a
  regression in your code; check `cat /sys/fs/cgroup/pids.current`
  before assuming so.

## Surfacing new ecosystem footguns

When OTP or ecosystem behaviour genuinely surprises you -- the
kind of "wait, that's not how it works" that would surprise the
next person too -- add an entry to `docs/upstream-footguns.md`.
That doc is an inward-facing audit checklist, scanned by
reviewer / auditor agents periodically rather than per-commit.
Bar for inclusion: "really unintuitive," not "every little
thing." The point is to keep the list signal-rich.

`docs/upstream-issues.md` is the sibling: outward-facing list of
things we'd file (or have filed) with upstream projects. Some
findings warrant entries in both -- the footgun was real on our
side AND upstream should clarify the contract.

## Build and test

The justfile recipes are the canonical entry points:

```bash
just gate        # fmt-check + check-layers (~3s) -- run before every commit
just preflight   # full local CI sweep -- run before push or when in doubt
```

`just preflight` delegates to `cargo xtask preflight`, which runs
the five workspace gates in order:

```bash
cargo fmt --check --all
cargo build --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo xtask check-layers
```

The BEAM-side toolchain (Erlang, Elixir, Gleam) is pinned in
`mise.toml` so differential tests, fixture regeneration, and
oracle generation all run against a known reference. Run
`mise install` once to fetch the pinned versions; `mise current`
verifies what is active.

## Genuine ambiguity

Where docs are silent or contradict, research the gap (check OTP
source, read existing patterns, trace the code) and form a
judgment. Document the reasoning in the relevant design doc or
plan. Design debt at this stage is more expensive than application
debt, so do not guess lightly, but also do not stop to ask
permission. The project expects autonomous decisions backed by
evidence. Escalate to the maintainer only when a decision has
material consequences beyond the current crate's scope and cannot
be reasonably reversed later.

## Commit messages

Conventional-commit format: `type[(scope)]: imperative
description`. Types: `feat`, `fix`, `docs`, `chore`, `refactor`.
Scope is the crate name with `erly-` prefix; brace-expand
siblings: `fix(erly-{erpc,code}-host-{blocking,tokio}): ...`.
Workspace-wide changes use `(workspace)` or omit the scope.
Imperative mood ("deliver", "expose", "wire", "drop"), no
trailing period. Subject lines to try to stay within 72 chars.

Body is present-tense narrative explaining what changed and
why. Non-trivial commits are expected to have one. Bug fixes
trace the root cause and reference OTP source or ADRs; new
features explain design rationale and OTP precedent. Multi-topic
commits use `##` headings to separate concerns. Bullet lists
for enumerations (new types, new functions, new tests). Wrap
body at 72 characters.

Do not include counts (if the content is listed, the reader
can count), or ephemeral tracking IDs that aren't part of an
issue tracking system or owned by the repo itself.
