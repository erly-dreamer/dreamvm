# 02: Roadmap

This doc is the sequencing of work: what gets picked up next,
what waits behind it, and why. The per-crate design contract
lives in the scope docs at `docs/crates/<name>.md`; the roadmap
points at them rather than restating them. `docs/process/plan.md`
holds the immediate *Now* item; the roadmap is the longer arc
the plan operates inside.

## Foundation buildout (current)

A directed wave that brings forward foundation-tier work which
was previously implicit phase-5+ scope, and widens four existing
foundation crates beyond their original narrow declared scope.
The buildout crosses layers 3 through 7; it is tracked as a
cross-phase effort rather than renumbered, since the existing
phase scaffolding still describes where each crate sits in the
dependency graph.

Nine new crates land as part of the buildout, plus the peer-side
Erlang library `rizer_companion`. Four existing crates widen
their declared scope (the already-shipped narrower surface
remains in tree; the at-a-glance Status flips to
`anticipated (widened scope)` until the new work catches up).
Per project discipline this is not framed as a version bump:
pre-1.0, scope is declared by the live scope doc and shipped
against; the previously declared narrow domain stops being a
release contract the moment the wider scope doc lands.

The buildout proceeds in five waves, sequenced by dependency
order rather than priority. Nothing downstream moves until its
predecessor wave is solid.

- **Wave 1 -- protocol-stack widening.** Fill out `rizer-erldist`,
  `rizer-erldist-blocking`, and `rizer-rpc` against their widened
  scope: atom-cache + SPAWN family + typed handshake errors;
  acceptor flow + lifecycle event stream + proactive
  backpressure + clock-source + health-check + stats;
  `erpc_call` + `server_call` + direct `gen_server_call` +
  cancellation. See the three scope docs for the full surface.
- **Wave 2 -- anchor and pool primitives.** `rizer-anchor` (plus
  the peer-side `rizer_companion` library), `rizer-dist-pool-blocking`,
  and `rizer-cluster-strategy` land together. The companion
  library also unblocks `rizer-cluster`'s `ets::first_keys`
  helper and the `Session` delegation to net-kernel / global
  codecs that the widened cluster scope declares.
- **Wave 3 -- fanout, TLS, rewriter.** `rizer-cluster-fanout`
  composes pool + strategy + cluster into multi-node fan-out
  with per-target failure isolation. `rizer-erldist-tls-blocking`
  ships rustls-backed TLS dist as sibling of the plaintext
  adapter. `rizer-erl-rewrite` lands as the AST-rewriter
  framework (desugar, renumber, instrument, uninstrument).
- **Wave 4 -- node participation.** `rizer-node-blocking` brings Mode B
  (peer-only) and Mode C (full listener + peer registry +
  mailbox + process registry), built on the pool, strategy,
  fanout, and the widened erldist-blocking acceptor flow. The
  first crate that makes a rizer process *act* as a BEAM node
  rather than only talking to one.
- **Wave 5 -- live coverage capstone.** `rizer-cover-blocking`
  composes `rizer-cover` (sans-io codec), `rizer-rpc`
  (native-path BIF calls), `rizer-erl-rewrite` (form-patch
  Instrument pass), `rizer-anchor` (cleanup-on-disconnect),
  `rizer-dist-pool-blocking` + `rizer-cluster-fanout` (fleet-wide
  surveys), and the widened `rizer-cluster` into one
  consumer-facing handle. This is the "last mile" application
  that motivates the buildout; it sits on essentially
  everything the earlier waves land.

### Foundation buildout at-a-glance

Nine new crates and four widened crates. Each row points at the
scope doc for the design contract.

| Crate                          | Tier | Wave | Status                       | Scope doc |
| ------------------------------ | ---- | ---- | ---------------------------- | --------- |
| `rizer-erldist`                | 4    | 1    | ready (v0.1)                 | `docs/crates/rizer-erldist.md` |
| `rizer-erldist-blocking`       | 5    | 1    | ready (v0.1)                 | `docs/crates/rizer-erldist-blocking.md` |
| `rizer-rpc`                    | 4    | 1    | ready (v0.1)                 | `docs/crates/rizer-rpc.md` |
| `rizer-anchor`                 | 6    | 2    | ready (v0.1)                 | `docs/crates/rizer-anchor.md` |
| `rizer-companion-beams`        | 2    | 2    | ready (v0.1)                 | `docs/crates/rizer-companion-beams.md` |
| `rizer_companion` (Erlang lib) | --   | 2    | ready (v0.1)                 | (peer-side `.erl` source shipped via `rizer-companion-beams`) |
| `rizer-dist-pool-blocking`     | 6    | 2    | ready (v0.1)                 | `docs/crates/rizer-dist-pool-blocking.md` |
| `rizer-cluster-strategy`       | 6    | 2    | ready (v0.1)                 | `docs/crates/rizer-cluster-strategy.md` |
| `rizer-cluster` (widened)      | 6    | 2    | ready (v0.1)                 | `docs/crates/rizer-cluster.md` |
| `rizer-cluster-blocking`       | 7    | 3    | ready (v0.1)                 | `docs/crates/rizer-cluster-blocking.md` |
| `rizer-cluster-fanout`         | 7    | 3    | ready (v0.1)                 | `docs/crates/rizer-cluster-fanout.md` |
| `rizer-erldist-tls-blocking`   | 5    | 3    | ready (v0.1)                 | `docs/crates/rizer-erldist-tls-blocking.md` |
| `rizer-erl-rewrite`            | 3    | 3    | ready (v0.1)                 | `docs/crates/rizer-erl-rewrite.md` |
| `rizer-node-blocking`          | 7    | 4    | ready (v0.1)                 | `docs/crates/rizer-node-blocking.md` |
| `rizer-cover-blocking`             | 7    | 5    | ready (v0.1)                 | `docs/crates/rizer-cover-blocking.md` |

### First steps

Concrete first moves once the buildout starts. Plan.md and
bootstrap.md cross-reference this section rather than restating
it.

- **Workspace `Cargo.toml`.** Add the nine new crates to the
  workspace `members` list as their skeletons land. Each crate
  is added in its own commit alongside its skeleton; do not
  pre-register empty crates.
- **Layer map.** Add the new crates to
  `crates/xtask/src/main.rs::layer_map` at their declared tiers
  (see the at-a-glance table). `cargo xtask check-layers`
  refuses to build dependents until each is registered.
- **Companion library + bundled-beam crate.** The peer-side
  Erlang library `rizer_companion` lives inside the new Rust
  crate `rizer-companion-beams` (under `companion/` in the
  crate's tree). xtask's `gen-companion-beams` target compiles
  the `.erl` source to `.beam` against each peer-OTP-range
  major via the mise registry, ships the `.beam` blobs as
  `include_bytes!()` constants, and exposes a tiny picker API
  for selecting the right blob at runtime. Required for
  `rizer-anchor`'s cleanup-on-disconnect path AND
  `rizer-cluster`'s `ets::first_keys` key iteration helper;
  both consumers `code:load_binary/3` the matching `.beam`
  over rpc before invoking the companion's entry points.
  Deployment story resolved (bundled `.beam` matrix as the
  default; rebar3 / mix.exs publication of the same `.erl`
  source as a parallel path when a consumer asks). See
  `docs/crates/rizer-companion-beams.md`.
- **Wave 1 widening.** Catch up the four widened crates against
  their scope docs: atom cache + SPAWN family on
  `rizer-erldist`; acceptor + lifecycle stream + backpressure +
  clock + health + stats + send_blocking on
  `rizer-erldist-blocking`; `erpc_call` + `server_call` +
  `gen_server_call` + cancellation on `rizer-rpc`;
  `ets::first_keys` + Session-level codec delegation on
  `rizer-cluster`.
- **Differential oracle probes.** Each new wire-format addition
  (atom cache header, SPAWN opcodes, native coverage BIFs, ...)
  gets an ADR-0008 oracle probe under
  `crates/xtask/oracles/<crate>/probe.erl` regenerated via
  `cargo xtask gen-<crate>-oracle` against the `mise.toml`-
  pinned BEAM toolchain.
- **`MockAdapter` feature additions.** Extend
  `rizer-otp-harness::mock::MockAdapter` for the new shapes
  wrappers need (acceptor-flow events, lifecycle-stream
  emissions, send-error injection variants). Per the
  `RecordingAdapter` pitfall in `CLAUDE.md`: extend the shared
  mock rather than reintroducing local adapters.
- **`OtpFixture` extensions.** Where new boot / shutdown races
  emerge in Wave 1+ (acceptor readiness, anchor cleanup
  completion), add focused helpers on `OtpFixture` rather than
  per-crate `wait_for_*` reimplementations. See the
  `application_controller` race note in plan.md *Open
  questions*.
- **Multi-OTP CI matrix.** Promote the deferred matrix
  (`docs/stewardship/multi-otp-fixtures.md`) when the second
  drift incident lands or contributor onboarding needs it.
  Atom-cache header shape and TLS dist defaults both vary
  across OTP versions; the foundation buildout will likely
  promote this. Needs `.github/workflows/matrix.yml`, a
  `just preflight-matrix` recipe, and a per-version
  `oracles/fixture-compile/` oracle.

## Upcoming (post-buildout)

### Future foundation work

Foundation-tier work deliberately out of scope for the current
buildout but anticipated as next-wave work. Each entry is listed
with its trigger; the scope doc (where one exists) carries the
design contract.

- **The analysis substrate** (`docs/design/04-analysis-substrate.md`).
  The reusable, generic type-analysis machinery rizer hosts, in
  dependency order: `rizer-types` (the set-theoretic BDD lattice,
  **ready (v0.1)** -- ADR 0027), `rizer-spec-lower` (the spec->lattice
  lowering bridge, **ready (v0.1)**), `rizer-types-stdlib` (OTP-faithful
  signature corpus, **ready (v0.1)** -- 38-module stdlib + kernel + `erlang`
  surface, completeness gate-enforced; an empirical sweep confirmed every
  documented function carries a `-spec`, so the corpus is complete for its
  declared domain and the `erl_bif_types`-overrides "gap" was a false
  premise -- the spec-less surface is all `-doc false` internals). The
  fan-out drove (and landed) several
  lower-tier fixes: `rizer-spec` accepting the `_` anonymous wildcard type
  variable, `rizer-erl-ast` folding binary compile-time integer expressions
  in type positions (`rand`'s `1 bsl N` range bounds), and `rizer-spec-lower`
  preserving declared parametric polymorphism + resolving erlang's
  predefined-builtin self-ref markers. Then -- shaped now, built when a
  concrete consumer is in view -- a faithful unified
  IR (`rizer-ir`), a call graph over that IR (generalizing the current
  Core-Erlang `rizer-callgraph`), and signature inference. The line is
  fact-computing substrate (rizer / future `erly-*`) vs analysis policy
  (rule definitions, severities, presentation -- an analyzer's product,
  not rizer's). The substrate is salsa-free by design. **Trigger** for
  items past `rizer-types-stdlib`: an analyzer or other concrete consumer
  being wired onto the substrate, so the IR and inference design is
  validated against real use rather than guessed. **The named consumer is
  the diarizer adoption** (the campaign's end goal): a thin first slice
  refactors diarizer's type module onto `rizer-types` + `rizer-types-stdlib`
  (dropping its salsa lattice -- the performance goal), keeping diarizer's
  own IR/inference initially; the IR/callgraph/inference migration is the
  second slice, anchored by that now-real consumer. This is the move that
  un-defers the whole tier. Maintainer greenlight pending; detail in
  `~/diarizer-core-refactor.md` and `docs/process/plan.md` *Now*.

- **`rizer-cluster-mutate`** -- the mutating sibling of
  `rizer-cluster`. Same `(PendingId, DistMessage, ReplyParser)`
  triple shape, same `Session` ergonomics, covering
  `erlang:exit/2`, `code:purge/1`, `application:start/1`,
  `register/2`, and the rest of the mutating BIF set. The
  per-family substrate it composes lands first via the
  wishlist sweep: `rizer-code`'s `purge` / `soft_purge`,
  `rizer-sys`'s `suspend` / `resume`, and
  `rizer-supervisor`'s `restart_child` / `terminate_child` /
  `delete_child`. Stub scope doc at
  `docs/crates/rizer-cluster-mutate.md`.
  **Trigger:** real consumer profile drives scope-doc
  finalization; first candidate is the rollout-tooling track
  once HCR safety lands.
- **`rizer-authorization`** -- capability-tier gating for
  tier-2+ operations (read-only / mutate-safe /
  mutate-with-risk / arbitrary-code tiers). Subjects include
  `rizer-cluster-mutate`, `rizer-hcr-safety`, and any future
  crate whose verbs cross tier boundaries. **Trigger:** likely
  after `rizer-cluster-mutate` lands and a tool-builder
  profile demands "let some agents read but not mutate."
- **`rizer-hcr-safety` (completion)** -- the v0.1 surface is in
  tree; the differential-analysis story against real HCR
  scenarios is partial. **Trigger:** deployment tooling
  (`rizer-rollout`) work that needs HCR safety verification
  beyond the v0.1 static-analysis paths.
- **Async sibling adapters** (`rizer-erldist-tokio`,
  `rizer-dist-pool-tokio`, friends). The sans-io codecs work
  uniformly with async adapters by construction; design needs
  to settle on the Tokio integration shape (`impl Adapter for
  async-self` versus a separate `AsyncAdapter` trait family).
  **Trigger:** a real consumer demanding async -- most likely
  a high-concurrency service that cannot tolerate
  per-connection thread overhead at hundreds-to-thousands of
  peers. ADR 0002 keeps foundation and protocol crates sans-io
  indefinitely; async adapters are themselves adapter-tier
  work and obey the same separation.

- **Anchor-paired safe-destructive convenience wrapper.** The
  primitive already exists: `rizer-anchor`'s
  `CleanupAction::Apply { module, function, args }` lets a
  consumer register an arbitrary peer-side cleanup MFA that
  runs on dist-channel disconnect (per its scope doc lines
  146-150). A consumer that calls `SysClient::suspend(name)` today
  can pair it with an `Anchor::install` carrying
  `Apply { sys, resume, [name] }` and the suspend auto-reverts
  if the consumer dies. Same shape works for
  `supervisor:terminate_child` paired with `restart_child`.
  Verbs that can't be reverted (`supervisor:delete_child`,
  `code:purge`) are out of scope for this pattern -- they're
  semantically one-way.

  The candidate work is a thin convenience wrapper that bundles
  the destructive-verb call with its paired-revert anchor
  install, removing the boilerplate and the
  forget-to-pair footgun. Shape:

  ```rust
  let guard = sys_live.suspend_anchored(&anchor_conn, name)?;
  // ...use suspended state...
  guard.resume()?;  // explicit; Drop fires the anchor revert
                    // on consumer crash.
  ```

  Lives in `rizer-sys-blocking` (and analogues in
  `rizer-supervisor-blocking`) per the capability-family-shape doc, not as
  a new crate. **Trigger:** an incident-response or rollout tool
  pays the boilerplate cost across enough call sites that the
  wrapper earns its place. Until then, the primitive composition
  (manual `SysClient::suspend` + manual `Anchor::install` +
  manual `Apply` action) is the documented path; the
  doc-comments on the destructive methods point at this. Cross-
  references: `rizer-anchor`'s scope doc *Public surface* for
  the `CleanupAction::Apply` variant, and the destructive-verb
  doc-comments in `rizer-sys-blocking`, `rizer-supervisor-blocking`,
  `rizer-code-blocking`.

### Application-tier candidates

- **`rizer-rollout`** -- safe staged deployment orchestration.
  Inputs: cluster snapshot, candidate release, intended HCR
  plan. Outputs: stage-by-stage execution with verification
  gates. Consumes `rizer-hcr-safety`,
  `rizer-cluster-mutate`, `rizer-anchor`, and
  `rizer-cluster-fanout`. The apex consumer of the foundation
  stack. **Trigger:** when deployment work becomes a forcing
  function for a real consumer profile.
- **Live-family extensions and candidates.**
  `rizer-crashdump-trigger` (safe trigger + capture for remote
  crash dumps; result feeds through `rizer-crashdump`) is a
  candidate; `rizer-beam-disasm` (ready (v0.1)) decodes the `Code`
  chunk that `rizer-beam-format` exposes as raw bytes;
  `rizer-elixir-spec` is a candidate sibling of `rizer-spec`
  on the Elixir side once `rizer-elixir-dbgi` lands.
- **`rizer-cover-report`** -- renders a `rizer-cover-blocking`
  `CoverageSnapshot` (or a `rizer-cover` on-disk `CoverData`) to
  standard report formats: lcov, cobertura, coveralls JSON, HTML.
  `rizer-cover-blocking` deliberately punts presentation to a sibling
  domain (it emits the typed primitive; this crate consumes it).
  Table-stakes for the coverage story end-to-end -- a tool builder
  measuring coverage expects to report it. Pure consumer of the
  snapshot type; no live-node dependency. **Trigger:** the
  coverage primitives are shipped (`rizer-cover` + `rizer-cover-blocking`
  are `ready`), so this is pullable now; sequence it when a
  consumer wants rendered output. **Shipped: ready (v0.1),
  `docs/crates/rizer-cover-report.md`.**
- **`rizer-cover-analyze`** -- coverage diff / delta / baseline
  comparison / per-PR attribution over snapshots. Distinct domain
  from rendering: this computes "what newly executed since the
  baseline," trend analysis, canary-promote gates. Consumes
  `rizer-cover-blocking` snapshots. **Trigger:** a consumer doing a
  canary-promote or PR-coverage gate, where the diff shape
  stabilises across two or more such tools (see `rizer-cover-blocking`
  open question 7).

## Phase 9.5: -live family (carve-out)

The static parsers in phase 9 read what BEAM tools wrote.
Phase 9.5 covers the dual: typed wrappers around live-node
queries and triggers. Each crate composes `rizer-rpc` and
`rizer-erldist-blocking` for the wire layer and surfaces
BEAM-aware semantics on top -- typed argument shapes, typed
result values, safety guardrails (match limits, time bounds,
automatic cleanup on consumer disconnect), and recipe-style
APIs where the underlying BIFs are easy to misuse.

Per ADR 0017, BIF-query wrappers in this group ship as a
**sans-io codec crate + `-blocking` sibling pair**. The sans-io
crate owns the wire encoders / decoders, typed reply shapes,
and typed error enum; the `-live` sibling owns the
connection-driving client. Pattern preserves the sans-io
property of consumers like `rizer-cluster` by construction at
the dep-graph level. Lifecycle-oriented `-live` crates
(`rizer-trace-blocking`, `rizer-msacc-blocking`, `rizer-anchor`,
`rizer-cover-blocking`) stay single-crate per ADR 0017's
"split when the seam is load-bearing" rule.

Shipped pairs and single-crate live wrappers are listed in the
*Foundations laid* section below. Scope docs at
`docs/crates/rizer-<name>.md` and
`docs/crates/rizer-<name>-live.md`.

Three further ADR-0017 pairs are queued by the tool-builder
wishlist sweep (consumer profile: the rizer-node operator tool in
`rizer-tools`): `rizer-code` + `rizer-code-blocking` (code-server
reads + purge mutations), `rizer-port-info` + `rizer-port-info-blocking`
(port enumeration and per-port info), and `rizer-file` +
`rizer-file-blocking` (file:read_file / list_dir / read_file_info).
Two existing pairs widen to absorb destructive verbs in the same
sweep: `rizer-sys` + `rizer-sys-blocking` gains `sys:suspend/1` and
`sys:resume/1`; `rizer-supervisor` + `rizer-supervisor-blocking` gains
`supervisor:restart_child/2`, `terminate_child/2`, and
`delete_child/2`. The pre-existing scope-doc framing that
reserved `rizer-sys-control` / `rizer-supervisor-control`
siblings for the mutating verbs is collapsed: mutations land in
the existing read-only -blocking crates. Future tier-based crate
feature flags can carve a read-only-by-construction subset if a
consumer profile surfaces; not earned at v0.1.

The `rizer-code` purge surface is the BIF-family substrate the
future `rizer-cluster-mutate` umbrella will compose alongside
other mutating BIF families (see *Future foundation work*
below); the pair lands first as the focused crate, the umbrella
later as the cross-family orchestration.

**`BlockingClient<A, E>` / `BlockingError` in `rizer-rpc-blocking` -- the shared `-blocking` client base. Built.** (Absorbed from `rizer-rpc-live` per ADR 0032.)
A survey of the 21 `-blocking` crates found 19 shared a byte-identical
client core: the struct (`adapter: A`, `rpc: Rpc`,
`peer_info: PeerInfo`, `rpc_timeout`), the `connect` /
`with_adapter` / `peer` / `close` constructors, and the send +
`drive` round-trip plumbing -- differing only in the per-crate typed
error. The base hosts a `BlockingClient<A, E>` core generic over a
`BlockingError` trait (`from_connect` / `from_adapter` /
`from_rpc_timeout` / `from_node_down`), so each crate keeps its own
typed error while the duplicated plumbing lives once. `rizer-cover-blocking`
(borrow-based) and the `TraceSession` / `CoverSession` lifecycle
wrappers stay separate; the connection half is what factors. The base
drives over both `DistConnection` and `rizer-node-blocking`'s `NodePeerHandle`
(ADR 0025) uniformly, since both are `Adapter`s. Per-instance
`rpc_timeout` configurability lives here rather than as 17 blind
field-adds. The 17 uniform wrappers migrate to the base in waves.

## Foundations laid (done)

Compressed summary of work already shipped. Each phase is
anchored in the scope docs of the crates that landed in it;
the at-a-glance table below names every crate, its tier, its
phase, and its status.

- **Phase 0 -- bootstrap.** Workspace skeleton, layer
  enforcement, ADRs, stewardship, design overview.
- **Phase 1 -- identity foundation.** `rizer-symbols` is the
  single layer-1 crate; everything depends on it.
- **Phase 2 -- BEAM format readers.** `rizer-etf`,
  `rizer-beam-format`, `rizer-erl-ast`, `rizer-cookie`,
  `rizer-boot-script`.
- **Phase 3 -- wire protocol (sans-io).** `rizer-epmd`,
  the initial narrow `rizer-erldist`, and the initial narrow
  `rizer-rpc`. The protocol-stack widening lands as Wave 1 of
  the buildout above.
- **Phase 4 -- protocol adapters.** `rizer-epmd-blocking` and
  the initial narrow `rizer-erldist-blocking`. Async siblings
  remain deferred per ADR 0002.
- **Phase 5 -- first validation app.** `rizer-cluster` (initial
  narrow scope) and `rizer-explorer`, the CLI/TUI validation
  app modeled on OTP `observer`. Cluster-tier widening
  continues in the buildout's Wave 2.
- **Phase 6 -- HCR safety primitives.** `rizer-spec`,
  `rizer-beam-diff`, `rizer-spec-diff`, `rizer-appup`,
  `rizer-relup`, `rizer-release`. `rizer-erl-rewrite` lands
  in the buildout's Wave 3.
- **Phase 6.5 -- shared substrate.** `rizer-erl-term` factored
  out for sys.config / rebar.lock / cprof consumers.
- **Phase 7 -- HCR safety analyzer.** `rizer-code-server-model`
  and the v0.1 surface of `rizer-hcr-safety`. Completion
  tracked under *Future foundation work* above.
- **Phase 7.5 -- focused-toolbox follow-on.**
  `rizer-app-resource`, `rizer-crashdump`,
  `rizer-crashdump-resolver`, `rizer-crashdump-diff`.
- **Phase 8 -- source analysis foundations.** `rizer-source`,
  `rizer-project`, `rizer-gleam-cache`, `rizer-core-erlang`,
  `rizer-behaviours`, `rizer-edoc`, `rizer-exdoc`,
  `rizer-project-lock`. Elixir AST split: `rizer-elixir-quoted`
  (source-text) and `rizer-elixir-dbgi` (compiled) anticipated
  per their scope docs. **Consumer now concrete:**
  `rizer-cover-blocking`'s form-patch path reads Elixir line coverage
  today via the peer-side `elixir_erl:debug_info(erlang_v1, ...)`
  backend conversion (no `-dbgi`/`-quoted` needed for line
  coverage), but Elixir *branch* reverse-mapping (synthetic line
  -> Elixir source position) is deferred precisely because it
  needs `rizer-elixir-dbgi` + `rizer-elixir-quoted` + a join
  layer. **Trigger:** schedule the build when Elixir branch
  reverse-mapping (or another Elixir-AST consumer such as
  `rizer-elixir-spec`) is pulled into active work.
- **Phase 9 -- format coverage, forensics, observability.**
  `rizer-trace-events`, `rizer-config`, `rizer-dets`,
  `rizer-ets-snapshot`, `rizer-disk-log`, `rizer-mnesia`,
  `rizer-ttb`, `rizer-tracer-client`, `rizer-fprof`,
  `rizer-eprof`, `rizer-cprof`, `rizer-project-probe`,
  `rizer-cover`, `rizer-msacc`, `rizer-instrument`,
  `rizer-dialect`.
- **Phase 9.5 -- live runtime adapters.** Blocking profiler
  adapters: `rizer-cprof-blocking`, `rizer-eprof-blocking`,
  `rizer-fprof-blocking`, `rizer-msacc-blocking`,
  `rizer-instrument-blocking`, `rizer-trace-blocking`. ADR-0017
  sans-io / -blocking pairs (shipped):
  `rizer-process-info`(+live), `rizer-system-info`(+live),
  `rizer-app-runtime`(+live), `rizer-pg`(+live),
  `rizer-global`(+live), `rizer-net-kernel`(+blocking),
  `rizer-supervisor`(+live), `rizer-persistent-term`(+blocking),
  `rizer-sys`(+live).
- **Phase 10 -- static analysis (partial).**
  `rizer-diagnostics`, `rizer-callgraph`, `rizer-xref`
  (modules-mode v0.1), and `rizer-childspec`. `rizer-types`,
  `rizer-typesig`, `rizer-dataflow`, `rizer-rules`,
  `rizer-checker` remain anticipated; `rizer-types` is the most
  complex crate in the stack and benefits from callgraph and
  diagnostics arriving first. `rizer-childspec` was built as a
  focused extractor of supervisor child specs from
  `supervisor:init/1` over `rizer-core-erlang` cerl, surfacing
  each child's `{id, start MFA, restart, shutdown, type, modules}`
  as typed values. The forcing function is concrete --
  `rizer-hcr-safety`'s "is this module named in a child spec?"
  finding has no home because child specs live in `init/1` source,
  not `.app` files. Named consumers: HCR-safety (child-spec-module
  findings), dead-code analysis (a child-spec'd module is
  reachable), and cross-module dependency analysis. Boundary vs
  `rizer-behaviours` (which records *which* modules are
  supervisors): `rizer-childspec` is the deeper, init/1-return-
  shape analysis, ADR 0010 oracle-inheriting view crate.

### Per-crate at-a-glance

Tier numbers below are planning estimates. The authoritative
layer map lives in `crates/xtask/src/main.rs` and is updated
when the crate actually lands. Scope docs at
`docs/crates/<name>.md` carry the design contract.

| Crate                          | Tier | Phase | Status |
| ------------------------------ | ---- | ----- | ------ |
| `rizer-symbols`                | 1    | 1     | ready (v0.1) |
| `rizer-etf`                    | 2    | 2     | ready (v0.1) |
| `rizer-beam-format`            | 2    | 2     | ready (v0.1) |
| `rizer-erl-ast`                | 2    | 2     | ready (v0.1) |
| `rizer-cookie`                 | 2    | 2     | ready (v0.1) |
| `rizer-boot-script`            | 2    | 2     | ready (v0.1) |
| `rizer-epmd`                   | 3    | 3     | ready (v0.1) |
| `rizer-erldist`                | 4    | 3     | ready (v0.1) |
| `rizer-rpc`                    | 4    | 3     | ready (v0.1) |
| `rizer-dist-pool-types`        | 4    | 1.5   | ready (v0.1) |
| `rizer-epmd-blocking`          | 5    | 4     | ready (v0.1) |
| `rizer-epmd-tokio`             | 5    | 2     | ready (v0.1) |
| `rizer-erldist-tokio`          | 5    | 2     | anticipated (Wave 2 of the concurrency buildout) |
| `rizer-erldist-tls-tokio`      | 5    | 2     | anticipated (Wave 2 of the concurrency buildout) |
| `rizer-rpc-tokio`              | 5    | 2     | anticipated (Wave 2 of the concurrency buildout) |
| `rizer-erldist-blocking`       | 5    | 4     | ready (v0.1) |
| `rizer-erldist-tls-blocking`   | 5    | 4     | ready (v0.1) |
| `rizer-cluster`                | 6    | 5     | ready (v0.1) |
| `rizer-cluster-strategy`       | 6    | 5     | ready (v0.1) |
| `rizer-dist-pool-blocking`     | 6    | 5     | ready (v0.1) |
| `rizer-anchor`                 | 6    | 5     | ready (v0.1) |
| `rizer_companion` (Erlang lib) | --   | 5     | anticipated |
| `rizer-cluster-blocking`       | 7    | 5     | ready (v0.1) |
| `rizer-cluster-fanout`         | 7    | 5     | ready (v0.1) |
| `rizer-node-blocking`          | 7    | 5     | ready (v0.1) |
| `rizer-node-tokio`             | 7    | 6     | anticipated (Mode A shipped; Mode B/C deferred) |
| `rizer-genserver-tokio`        | 8    | 7     | anticipated (Wave 7 of the concurrency buildout) |
| `rizer-supervisor-host-tokio`  | 8    | 7     | anticipated (Wave 7 of the concurrency buildout) |
| `rizer-pg-host-blocking`       | 8    | 8     | anticipated (Wave 8 of the concurrency buildout; local-node surface; peer-broadcast deferred) |
| `rizer-pg-host-tokio`          | 8    | 8     | anticipated (Wave 8 of the concurrency buildout; Mode A; local-node surface; peer-broadcast deferred) |
| `rizer-cover-blocking`             | 7    | 5     | ready (v0.1) |
| `rizer-cover-types`            | 4    | 9     | ready (v0.1) |
| `rizer-cover-report`           | 5    | 9     | ready (v0.1) |
| `rizer-erl-rewrite`            | 3    | 6     | ready (v0.1) |
| `rizer-explorer`               | 9    | 5     | ready (v0.1) |
| `rizer-spec`                   | 3    | 6     | ready (v0.1) |
| `rizer-beam-diff`              | 3    | 6     | ready (v0.1) |
| `rizer-spec-diff`              | 4    | 6     | ready (v0.1) |
| `rizer-appup`                  | 3    | 6     | ready (v0.1) |
| `rizer-dialect`                | 3    | 9.5   | ready (v0.1) |
| `rizer-relup`                  | 3    | 6     | ready (v0.1) |
| `rizer-release`                | 3    | 6     | ready (v0.1) |
| `rizer-erl-term`               | 2    | 6.5   | ready (v0.1) |
| `rizer-code-server-model`      | 5    | 7     | ready (v0.1) |
| `rizer-hcr-safety`             | 7    | 7     | ready (v0.1) |
| `rizer-source`                 | 2    | 8     | ready (v0.1) |
| `rizer-project`                | 3    | 8     | ready (v0.1) |
| `rizer-app-resource`           | 3    | 7.5   | ready (v0.1) |
| `rizer-gleam-cache`            | 2    | 8     | ready (v0.1) |
| `rizer-core-erlang`            | 3    | 8     | ready (v0.1) |
| `rizer-behaviours`             | 4    | 8     | ready (v0.1) |
| `rizer-edoc`                   | 3    | 8     | ready (v0.1) |
| `rizer-exdoc`                  | 3    | 8     | ready (v0.1) |
| `rizer-elixir-quoted`          | 3    | 8     | ready (v0.1) |
| `rizer-elixir-dbgi`            | 2    | 8     | ready (v0.1) |
| `rizer-elixir-spec`            | 3    | 8     | ready (v0.1) |
| `rizer-project-lock`           | 4    | 8     | ready (v0.1) |
| `rizer-crashdump`              | 3    | 7.5   | ready (v0.1) |
| `rizer-crashdump-resolver`     | 4    | 7.5   | ready (v0.1) |
| `rizer-crashdump-diff`         | 4    | 7.5   | ready (v0.1) |
| `rizer-crashdump-trigger`      | 5    | 9.5   | candidate |
| `rizer-trace-events`           | 3    | 9     | ready (v0.1) |
| `rizer-config`                 | 3    | 9     | ready (v0.1) |
| `rizer-dets`                   | 2    | 9     | ready (v0.1) |
| `rizer-ets-snapshot`           | 3    | 9     | ready (v0.1) |
| `rizer-disk-log`               | 2    | 9     | ready (v0.1) |
| `rizer-mnesia`                 | 3    | 9     | ready (v0.1) |
| `rizer-ttb`                    | 4    | 9     | ready (v0.1) |
| `rizer-fprof`                  | 3    | 9     | ready (v0.1) |
| `rizer-tracer-client`          | 4    | 9     | ready (v0.1) |
| `rizer-eprof`                  | 3    | 9     | ready (v0.1) |
| `rizer-cprof`                  | 3    | 9     | ready (v0.1) |
| `rizer-project-probe`          | 4    | 9     | ready (v0.1) |
| `rizer-cover`                  | 3    | 9     | anticipated (widened scope) |
| `rizer-app-src`                | --   | 9     | declined |
| `rizer-beam-disasm`            | 3    | 9     | ready (v0.1) |
| `rizer-msacc`                  | 3    | 9     | ready (v0.1) |
| `rizer-instrument`             | 3    | 9     | ready (v0.1) |
| `rizer-rpc-blocking` (+ `BlockingClient`)| 5    | 9.5   | ready (v0.1) |
| `rizer-cprof-blocking`             | 5    | 9.5   | ready (v0.1) |
| `rizer-eprof-blocking`             | 5    | 9.5   | ready (v0.1) |
| `rizer-fprof-blocking`         | 5    | 9.5   | ready (v0.1) |
| `rizer-msacc-blocking`         | 5    | 9.5   | ready (v0.1) |
| `rizer-instrument-blocking`    | 5    | 9.5   | ready (v0.1) |
| `rizer-trace-blocking`         | 5    | 9.5   | ready (v0.1) |
| `rizer-process-info` + `-blocking` | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `rizer-system-info` + `-blocking`  | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `rizer-app-runtime` + `-blocking`  | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `rizer-pg` + `-blocking`           | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `rizer-global` + `-blocking`       | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `rizer-net-kernel` + `-blocking` | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `rizer-supervisor` + `-blocking`   | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair, widened with destructive verbs) |
| `rizer-persistent-term` + `-blocking` | 4+5 | 9.5  | ready (v0.1, ADR 0017 pair) |
| `rizer-sys` + `-blocking`          | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair, widened with destructive verbs) |
| `rizer-port-info` + `-blocking`    | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `rizer-code` + `-blocking`         | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `rizer-file` + `-blocking`         | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `rizer-diagnostics`            | 2    | 10    | ready (v0.1) |
| `rizer-callgraph`              | 5    | 10    | ready (v0.1) |
| `rizer-childspec`              | 5    | 10    | ready (v0.1) |
| `rizer-xref`                   | 5    | 10    | ready (v0.1, modules-mode) |
| `rizer-types`                  | 2    | 10    | ready (v0.1) |
| `rizer-spec-lower`             | 4    | 10    | ready (v0.1) |
| `rizer-types-stdlib`           | 3    | 10    | ready (v0.1) |
| `rizer-ir`                     | 4    | 10    | anticipated |
| `rizer-typesig` ...            | 5+   | 10    | anticipated |
| `rizer-cluster-mutate`         | 6    | --    | anticipated |
| `rizer-authorization`          | 6    | --    | anticipated |
| `rizer-rollout`                | 9    | 11    | anticipated |

Pair rows (`+ -live`) are ADR-0017 sans-io / -live pairs: the
bare-named crate is the sans-io codec, the `-live` sibling is
the live client. The pair is the planning unit; tracking them
as separate rows would double the table without adding signal.

## Sequencing principles

- **Foundations before applications.** A crate at tier N does
  not ship before tier N-1 is solid for the consumers tier N
  has in mind. Skipping this is the failure mode where every
  layer is built on the previous one's TODOs.
- **Validate with a real consumer at each plateau.** A
  foundation is "solid" only when something real uses it.
  After each foundation wave or phase, exercise the surface
  with a small application; gaps that do not show up in unit
  tests show up here.
- **Focused crates earn their place.** A crate enters the
  roadmap when it has a clear, single responsibility, a
  notional consumer profile, and a clean boundary against its
  neighbours. A specific external consumer is not required;
  the toolbox grows by adding focused, well-shaped pieces.
  What we decline is the *shapeless* new crate. See
  `docs/stewardship/scope-and-completeness.md`.
- **Adapter crates exist to keep foundations focused.** Per
  ADRs 0002 / 0003 / 0017, foundations stay sans-io and
  salsa-free. Adapter crates (`-sync`, `-salsa`, `-blocking`,
  `-live`) are separate crates rather than features on their
  bases precisely so each piece stays focused on one
  responsibility.
- **Static parsing is not the whole toolbox.** Static parsers
  read what BEAM tools wrote; live-node adapters trigger BEAM
  functionality and surface the result. Both are toolbox
  primitives.
- **Follow the OTP reference, not memory.** Format and protocol
  crates cite the OTP source (`erts/doc/guides/`,
  `lib/kernel/src/`, `lib/stdlib/src/`) as canonical. We do
  not guess bit layouts or message shapes.

## How to interpret status

Status values used in the at-a-glance table and the prose
above.

- **`ready (vX.Y)`** -- shipped per ADR 0005's
  release-readiness checklist. The scope doc declares the crate
  ready and the declared tests pass (real fixtures, round-trip
  properties, fuzz where applicable, differential against OTP
  where applicable).
- **`anticipated`** -- named on the roadmap with a clear
  consumer profile, deps known, sequencing in mind; will land
  when its turn comes. Where the buildout's wave sequencing
  applies, the wave is named above.
- **`anticipated (widened scope)`** -- a previously shipped
  crate whose scope doc now declares a wider domain. The
  already-shipped narrower surface remains in tree; the
  Status flips back to `ready` when the wider scope is met.
- **`candidate`** -- well-shaped enough to know it earns its
  place under the toolbox philosophy, deps shipped or
  near-shipped, but no specific commitment to sequencing yet.
- **`declined`** -- a previously listed candidate where
  stewardship review concluded the shape is wrong. Declined
  entries stay in the table for the audit trail; the prose
  describes the reasoning.

The reasoning behind these gates lives in
`docs/stewardship/scope-and-completeness.md`. Plan.md picks
the immediate work from the *anticipated* set; the roadmap
keeps the longer sequence visible without forcing premature
commitments.

## Cross-cutting concerns

- **Salsa adapters.** Per ADR 0003, `rizer-<base>-salsa`
  adapter crates land when an incremental consumer demands
  them. **No such consumer is in view:** the analysis
  substrate (`docs/design/04-analysis-substrate.md`) is
  salsa-free by design, and the analyzer that would have been
  the consumer is going salsa-free too (its incrementality is
  content-hash caching + explicit dependency edges, not
  salsa). ADR 0003 stays valid -- foundations are salsa-free
  regardless -- but the anticipated `-salsa` adapters
  (`rizer-beam-format-salsa`, `rizer-source-salsa`,
  `rizer-erl-ast-salsa`) are not being built; salsa stays out
  of the workspace. If a future incremental consumer surfaces,
  the adapters land then.
- **Test infrastructure.** `rizer-fixtures` (build-time
  xtask) compiles real Erlang / Elixir / Gleam sources to
  BEAMs and captures real ETF blobs and dist sessions, then
  commits the bytes. `rizer-otp-harness` (test-only) spins
  up an ephemeral epmd + erl pair for the phase-9.5 realotp
  suites. See `docs/crates/rizer-otp-harness.md`.
- **Multi-OTP fixture support.** Several crates defer
  fixtures against OTP versions other than the pinned
  `mise.toml` version. The blocker is xtask infrastructure
  that regenerates version-tagged fixture sets on demand
  (`cargo xtask gen-<crate>-fixtures --otp 26`).
- **LSP.** Not on the roadmap. If a rizer LSP server emerges,
  it pulls on the static analysis pipeline and is itself
  application-tier; we will reach for `lsp-server` and
  `lsp-types` directly rather than building LSP framework
  primitives.

## Open questions

Decisions not yet made; each becomes an ADR or scope-doc
commitment when the relevant work begins.

1. **`rizer-rpc` shape (widened).** The Wave 1 widening adds
   `erpc_call`, `server_call`, the direct `gen_server_call`
   shape, and cancellation. Final API surface decides at scope-
   doc finalization.
2. ~~**Set-theoretic lattice ownership.**~~ **Resolved
   (ADR 0027).** Copy the *algorithm* out of diarizer, replace
   its salsa interner with a self-contained arena BDD-manager
   (`Type` = `Copy` index into an explicit `TypeCtx`), ship as
   rizer's own crate. No shared crate; the two diverge. Driven
   by both ADR 0003 (salsa-free foundations) and hot-path
   performance. See `docs/crates/rizer-types.md` and
   `docs/design/04-analysis-substrate.md`.
3. **Async adapter shape.** Single `AsyncAdapter` re-exported
   from `rizer-erldist` versus a separate async trait family.
   Decide if and when an async consumer materialises.
4. **Authorization seam.** Where does the capability gate
   live -- on the `Session` method, on the underlying verb,
   on a wrapping `AuthorizedSession`? Needs at least one
   subject crate (`rizer-cluster-mutate`) in hand to nail
   down.

### Resolved (kept for the audit trail)

- ~~Atom interner shape.~~ Resolved phase 1: `Arc<str>` backed,
  no global interner. See `docs/crates/rizer-symbols.md`.
- ~~`Pid` ergonomics.~~ Resolved phase 1: private fields, smart
  constructors with typed `ConstructionError`. See
  `docs/crates/rizer-symbols.md`.
- ~~Differential test harness portability.~~ Resolved by
  ADR 0008: oracles are committed files; OTP is needed only
  for regeneration.
- ~~`rizer-diagnostics` vs LSP types.~~ Resolved at scope-doc
  time (phase 10): rizer-native shape. LSP projection deferred
  to a future bridge crate. See
  `docs/crates/rizer-diagnostics.md`.
- ~~Cluster crate granularity.~~ Resolved by Wave 2 widening:
  `rizer-cluster` stays single crate with submodules;
  fan-out and pool concerns split into their own crates
  (`rizer-cluster-fanout`, `rizer-dist-pool-blocking`).

## When to revisit this doc

- After each wave or phase ships, update the status column
  and tighten the next item's scope based on what we learned.
- When a new application is proposed, add its dependencies as
  anticipated entries and reorder the queue if it changes
  priorities.
- When an open question gets answered, link the answering
  ADR or scope doc and remove it from the list.

---

## Concurrency buildout (next major effort)

Per ADR 0028-0032. Foundation buildout is largely complete;
the concurrency direction is the next major effort. Master
strategy: `06-concurrency-direction.md`. Sequencing rationale
and detailed wave descriptions: `roadmap/new-crates-and-tiers.md`
(in the draft directory) and below.

| Wave | New crates | Renames | Notes |
|---|---|---|---|
| 0 | 0 | 0 | Docs only (this doc) |
| 1 | 0 | ~22 | Pure rename sweep per ADR 0032 (21 `-live` crates + `rizer-dist-pool` + `rizer-node`; `rizer-rpc-live` absorbed into `rizer-rpc-blocking` -- done) |
| 2 | 4 | 0 | Async adapter + EPMD + RPC |
| 3 | 1-2 | 0 | Async pool |
| 4 | ~17 | 0 | Async clients |
| 5 | 2 | 0 | Host tier 1 (blocking) |
| 6 | 1 | 0 | Async node rewrite |
| 7 | 2 | 0 | Host tier 1 (tokio) |
| 8 | 6 | 0 | Host tier 2 (both runtimes) |
| 9 | 6 | 0 | Host tier 3 (both runtimes) |
| 10 | 0-3 | 0 | Deferred opportunistic |

### Wave 0 -- docs (complete)

Stewardship updates, ADRs 0028-0032, design docs 06-08 + glossary.
No code changes.

### Wave 1 -- naming sweep

No new crates. Rename per ADR 0032. Every `-live` crate
already has a sans-io codec sibling; the sweep is pure rename.

Renames:
- `rizer-dist-pool` -> `rizer-dist-pool-blocking`
- `rizer-node` -> `rizer-node-blocking`
- Every `rizer-*-live` -> `rizer-*-blocking`.

Special case (done): `rizer-rpc-live` was **absorbed into**
the existing `rizer-rpc-blocking` (the synchronous RPC driver).
`LiveClient<A, E>` moved into `rizer-rpc-blocking` and renamed
to `BlockingClient<A, E>`; `LiveError` renamed to
`BlockingError`; `rizer-rpc-live` deleted. See ADR 0032 caveat.

### Wave 1.5 -- shared pool types

**`rizer-dist-pool-types`** (layer 4, sans-io). Holds
`PoolConfig`, `PoolEvent`, `PeerDownReason`, `PeerSnapshot`,
`PeerState`, `ReconnectPolicy`, `FanOutResult`, `FanOutError`,
`SkipReason`, `PoolError`, `ConnectError`, `ShutdownResult`.
Extracted so the blocking and tokio pool crates are siblings
rather than one depending on the other for shared type
definitions.

### Wave 2 -- async adapter tier

Four new crates + harness surface:

- **`rizer-epmd-tokio`** -- tokio EPMD client.
- **`rizer-erldist-tokio`** -- tokio `AsyncAdapter` over
  `tokio::net::TcpStream`. Inherits the differential oracle
  of `rizer-erldist` per ADR 0016.
- **`rizer-erldist-tls-tokio`** -- TLS variant using
  `tokio-rustls`.
- **`rizer-rpc-tokio`** -- async RPC driver; per-peer background
  task driving `Rpc::on_event`.
- **`rizer-otp-harness`** async surface -- `MockAsyncAdapter`
  behind a `mock-tokio` feature (not a new crate).

### Wave 3 -- async pool tier

- **`rizer-dist-pool-tokio`** -- task-per-peer pool over
  `AsyncAdapter`. Public API mirrors `rizer-dist-pool-blocking`.
  Cancellation-safe across all public APIs.
- **`rizer-dist-pool-tokio-local`** (deferred; see Wave 10) --
  single-threaded variant for `LocalSet` / per-core consumers.

### Wave 4 -- async capability client tier

For every capability codec, add a `-tokio` client (one per
existing blocking sibling). Mechanical; parallelisable across
agents.

Landed: `rizer-supervisor-tokio`, `rizer-pg-tokio`, `rizer-global-tokio`,
`rizer-app-runtime-tokio`, `rizer-net-kernel-tokio`, `rizer-cluster-tokio`,
`rizer-code-tokio`, `rizer-process-info-tokio`, `rizer-system-info-tokio`,
`rizer-msacc-tokio`, `rizer-persistent-term-tokio`.

Remaining: `rizer-trace-tokio`, `rizer-statistics-tokio`,
`rizer-cover-tokio`, `rizer-cprof-tokio`, `rizer-eprof-tokio`,
`rizer-fprof-tokio`.

### Wave 5 -- host tier 1 (blocking)

Builds on `rizer-node-blocking`. Surfaces Node API extensions
(handler registration, sys-message routing); the API surface
stabilises here before the tokio node rewrite.

- **`rizer-genserver-blocking`** -- gen_server callback model.
  Trait `init` / `handle_call` / `handle_cast` / `handle_info`
  / `terminate`. Routes incoming gen_call envelopes; replies
  via `reply_gen_call`. Includes `spawn_genserver` helper.
- **`rizer-supervisor-host-blocking`** -- local supervisor tree
  on top of `rizer-node-blocking`. Restart strategies,
  intensity, child types, shutdown timeouts.

### Wave 6 -- `rizer-node-tokio`

Tokio implementation of the Mode-B / Mode-C Rust-side BEAM
node. **This is a rewrite, not a port**: `rizer-node-blocking`
uses `Rc<RefCell<NodeCore>>` (it's `!Send`); the tokio variant
requires either `Arc<Mutex<NodeCore>>` or the actor pattern.
Choice made against the API surface settled in Wave 5.

### Wave 7 -- host tier 1 (tokio)

- **`rizer-genserver-tokio`** -- same callback model as the
  blocking sibling against `rizer-node-tokio`.
- **`rizer-supervisor-host-tokio`** -- same restart machinery
  against `rizer-node-tokio`.

### Wave 8 -- host tier 2 (both runtimes)

- **`rizer-pg-host-{blocking,tokio}`** -- local pg scope
  participant; implements OTP's modern `pg` protocol (CRDT-style
  broadcast; scope doc pins OTP version range, the protocol
  changed in OTP 23).
- **`rizer-erpc-host-{blocking,tokio}`** -- incoming erpc spawn
  requests; alias-reply pattern, reply-mode flags.
- **`rizer-code-host-{blocking,tokio}`** -- respond to peer-side
  `code:which_module_is_loaded`, `code:get_object_code`,
  `code:load_module` etc.

### Wave 9 -- host tier 3 (both runtimes)

- **`rizer-global-host-{blocking,tokio}`** -- local participation
  in the `global` name registry (lock-set protocol; substantially
  heavier than pg).
- **`rizer-io-host-{blocking,tokio}`** -- handle io_protocol
  messages targeting our group leader.
- **`rizer-net-kernel-host-{blocking,tokio}`** -- respond to peer
  `net_kernel:nodename`, `get_state`, `get_net_ticktime`, `allowed`.

### Wave 10 -- opportunistic / deferred

Items from above with deferred-with-trigger status:
- `rizer-dist-pool-tokio` `Multiplexed` layout (trigger: workload
  demonstrating `TaskPerPeer` overhead dominance).
- `rizer-dist-pool-tokio` `tokio-console` integration (behind a
  `console` feature; trigger: consumer debuggability need).
- `rizer-dist-pool-tokio-local` single-threaded variant (trigger:
  consumer needs `LocalSet` / per-core architecture).

### Sequencing constraints

- Wave 0 lands first (docs / direction).
- Wave 1 (rename sweep) is mechanical; can be parallelised
  across agents.
- Wave 2 requires `rizer-erldist`'s `AsyncAdapter` trait to land
  (included in Wave 2).
- Waves 3 and 4 run mostly in parallel after Wave 2.
- Wave 5 requires Wave 1 settled (`rizer-node-blocking` renamed)
  and surfaces Node API extensions.
- Wave 6 (`rizer-node-tokio` rewrite) requires Wave 5's API
  surface to be stable.
- Wave 7 requires Wave 6.
- Waves 8 and 9 require Waves 5-7.
- Wave 10 is opportunistic; revisit when triggers fire.
