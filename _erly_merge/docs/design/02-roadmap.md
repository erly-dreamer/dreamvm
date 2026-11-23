# 02: Roadmap

This doc is the sequencing of work: what gets picked up next,
what waits behind it, and why. The per-crate design contract
lives in the scope docs at `docs/crates/<name>.md`; the roadmap
points at them rather than restating them. `docs/process/plan.md`
holds the immediate *Now* item; the roadmap is the longer arc
the plan operates inside.

## Foundation buildout (complete)

A directed wave that brought foundation-tier work forward (work
that had been implicit phase-5+ scope) and widened four existing
foundation crates beyond their original narrow declared scope.
The buildout crossed layers 3 through 7; it is tracked as a
cross-phase effort rather than renumbered, since the existing
phase scaffolding still describes where each crate sits in the
dependency graph.

Nine new crates landed as part of the buildout, plus the peer-side
Erlang library `erly_companion`. Four existing crates widened
their declared scope; per project discipline this was not framed
as a version bump (pre-1.0, scope is declared by the live scope
doc and shipped against).

The buildout proceeded in five waves, sequenced by dependency
order. The at-a-glance table below shows every crate now at
`ready (v0.1)`.

- **Wave 1 -- protocol-stack widening.** Fill out `erly-erldist`,
  `erly-erldist-blocking`, and `erly-rpc` against their widened
  scope: atom-cache + SPAWN family + typed handshake errors;
  acceptor flow + lifecycle event stream + proactive
  backpressure + clock-source + health-check + stats;
  `erpc_call` + `server_call` + direct `gen_server_call` +
  cancellation. See the three scope docs for the full surface.
- **Wave 2 -- anchor and pool primitives.** `erly-anchor` (plus
  the peer-side `erly_companion` library), `erly-dist-pool-blocking`,
  and `erly-cluster-strategy` land together. The companion
  library also unblocks `erly-cluster`'s `ets::first_keys`
  helper and the `Session` delegation to net-kernel / global
  codecs that the widened cluster scope declares.
- **Wave 3 -- fanout, TLS, rewriter.** `erly-cluster-fanout`
  composes pool + strategy + cluster into multi-node fan-out
  with per-target failure isolation. `erly-erldist-tls-blocking`
  ships rustls-backed TLS dist as sibling of the plaintext
  adapter. `erly-erl-rewrite` lands as the AST-rewriter
  framework (desugar, renumber, instrument, uninstrument).
- **Wave 4 -- node participation.** `erly-node-blocking` brings Mode B
  (peer-only) and Mode C (full listener + peer registry +
  mailbox + process registry), built on the pool, strategy,
  fanout, and the widened erldist-blocking acceptor flow. The
  first crate that makes a erly process *act* as a BEAM node
  rather than only talking to one.
- **Wave 5 -- live coverage capstone.** `erly-cover-blocking`
  composes `erly-cover` (sans-io codec), `erly-rpc`
  (native-path BIF calls), `erly-erl-rewrite` (form-patch
  Instrument pass), `erly-anchor` (cleanup-on-disconnect),
  `erly-dist-pool-blocking` + `erly-cluster-fanout` (fleet-wide
  surveys), and the widened `erly-cluster` into one
  consumer-facing handle. This is the "last mile" application
  that motivates the buildout; it sits on essentially
  everything the earlier waves land.

### Foundation buildout at-a-glance

Nine new crates and four widened crates. Each row points at the
scope doc for the design contract.

| Crate                          | Tier | Wave | Status                       | Scope doc |
| ------------------------------ | ---- | ---- | ---------------------------- | --------- |
| `erly-erldist`                | 4    | 1    | ready (v0.1)                 | `docs/crates/erly-erldist.md` |
| `erly-erldist-blocking`       | 5    | 1    | ready (v0.1)                 | `docs/crates/erly-erldist-blocking.md` |
| `erly-rpc`                    | 4    | 1    | ready (v0.1)                 | `docs/crates/erly-rpc.md` |
| `erly-anchor`                 | 6    | 2    | ready (v0.1)                 | `docs/crates/erly-anchor.md` |
| `erly-companion-beams`        | 2    | 2    | ready (v0.1)                 | `docs/crates/erly-companion-beams.md` |
| `erly_companion` (Erlang lib) | --   | 2    | ready (v0.1)                 | (peer-side `.erl` source shipped via `erly-companion-beams`) |
| `erly-dist-pool-blocking`     | 6    | 2    | ready (v0.1) | `docs/crates/erly-dist-pool-blocking.md` |
| `erly-cluster-strategy`       | 6    | 2    | ready (v0.1)                 | `docs/crates/erly-cluster-strategy.md` |
| `erly-cluster` (widened)      | 6    | 2    | ready (v0.1)                 | `docs/crates/erly-cluster.md` |
| `erly-cluster-blocking`       | 7    | 3    | ready (v0.1)                 | `docs/crates/erly-cluster-blocking.md` |
| `erly-cluster-fanout`         | 7    | 3    | ready (v0.1)                 | `docs/crates/erly-cluster-fanout.md` |
| `erly-erldist-tls-blocking`   | 5    | 3    | ready (v0.1)                 | `docs/crates/erly-erldist-tls-blocking.md` |
| `erly-erl-rewrite`            | 3    | 3    | ready (v0.1)                 | `docs/crates/erly-erl-rewrite.md` |
| `erly-node-blocking`          | 7    | 4    | ready (v0.1)                 | `docs/crates/erly-node-blocking.md` |
| `erly-cover-blocking`             | 7    | 5    | ready (v0.1)                 | `docs/crates/erly-cover-blocking.md` |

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
  Erlang library `erly_companion` lives inside the new Rust
  crate `erly-companion-beams` (under `companion/` in the
  crate's tree). xtask's `gen-companion-beams` target compiles
  the `.erl` source to `.beam` against each peer-OTP-range
  major via the mise registry, ships the `.beam` blobs as
  `include_bytes!()` constants, and exposes a tiny picker API
  for selecting the right blob at runtime. Required for
  `erly-anchor`'s cleanup-on-disconnect path AND
  `erly-cluster`'s `ets::first_keys` key iteration helper;
  both consumers `code:load_binary/3` the matching `.beam`
  over rpc before invoking the companion's entry points.
  Deployment story resolved (bundled `.beam` matrix as the
  default; rebar3 / mix.exs publication of the same `.erl`
  source as a parallel path when a consumer asks). See
  `docs/crates/erly-companion-beams.md`.
- **Wave 1 widening.** Catch up the four widened crates against
  their scope docs: atom cache + SPAWN family on
  `erly-erldist`; acceptor + lifecycle stream + backpressure +
  clock + health + stats + send_blocking on
  `erly-erldist-blocking`; `erpc_call` + `server_call` +
  `gen_server_call` + cancellation on `erly-rpc`;
  `ets::first_keys` + Session-level codec delegation on
  `erly-cluster`.
- **Differential oracle probes.** Each new wire-format addition
  (atom cache header, SPAWN opcodes, native coverage BIFs, ...)
  gets an ADR-0008 oracle probe under
  `crates/xtask/oracles/<crate>/probe.erl` regenerated via
  `cargo xtask gen-<crate>-oracle` against the `mise.toml`-
  pinned BEAM toolchain.
- **`MockAdapter` feature additions.** Extend
  `erly-otp-harness::mock::MockAdapter` for the new shapes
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
- **Multi-OTP release matrix.** `otp-matrix.toml` and
  `just preflight-matrix` now provide the release-readiness
  gate for live OTP peers and Elixir form-patch canaries.
  Per-crate row-specific fixture artifacts remain opt-in via
  `docs/stewardship/multi-otp-fixtures.md`; promote a CI
  fixture-regeneration lane when multiple crates need committed
  multi-OTP fixture corpora.

## Upcoming (post-buildout)

### Future foundation work

Foundation-tier work deferred-with-trigger: each entry is bounded
engineering with a stated forcing function. The scope doc (where one
exists) carries the design contract.

- **The analysis substrate** (`docs/design/04-analysis-substrate.md`).
  The reusable, generic type-analysis machinery erly hosts, in
  dependency order: `erly-types` (the set-theoretic BDD lattice,
  **ready (v0.1)** -- ADR 0027), `erly-spec-lower` (the spec->lattice
  lowering bridge, **ready (v0.1)**), `erly-types-stdlib` (OTP-faithful
  signature corpus, **ready (v0.1)** -- 38-module stdlib + kernel + `erlang`
  surface, completeness gate-enforced; an empirical sweep confirmed every
  documented function carries a `-spec`, so the corpus is complete for its
  declared domain and the `erl_bif_types`-overrides "gap" was a false
  premise -- the spec-less surface is all `-doc false` internals). The
  fan-out drove (and landed) several
  lower-tier fixes: `erly-spec` accepting the `_` anonymous wildcard type
  variable, `erly-erl-ast` folding binary compile-time integer expressions
  in type positions (`rand`'s `1 bsl N` range bounds), and `erly-spec-lower`
  preserving declared parametric polymorphism + resolving erlang's
  predefined-builtin self-ref markers. Then -- shaped now, built when a
  concrete consumer is in view -- a faithful unified
  IR (`erly-ir`), a call graph over that IR, and signature inference. The line is
  fact-computing substrate (erly / future `erly-*`) vs analysis policy
  (rule definitions, severities, presentation -- an analyzer's product,
  not erly's). The substrate is salsa-free by design. **Trigger** for
  items past `erly-types-stdlib`: an analyzer or other concrete consumer
  being wired onto the substrate, so the IR and inference design is
  validated against real use rather than guessed. The named consumer is
  an analyser that adopts `erly-types` + `erly-types-stdlib` (dropping
  a salsa-coupled lattice -- the performance goal), using erly's own
  IR/callgraph/inference. This is the move that un-defers the whole tier.
  Maintainer greenlight pending; detail in `docs/process/plan.md` *Now*.

- **`erly-cluster-mutate`** -- the mutating sibling of
  `erly-cluster`. Same `(PendingId, DistMessage, ReplyParser)`
  triple shape, same `Session` ergonomics, covering
  `erlang:exit/2`, `code:purge/1`, `application:start/1`,
  `register/2`, and the rest of the mutating BIF set. The
  per-family substrate it composes lands first via the
  wishlist sweep: `erly-code`'s `purge` / `soft_purge`,
  `erly-sys`'s `suspend` / `resume`, and
  `erly-supervisor`'s `restart_child` / `terminate_child` /
  `delete_child`. Stub scope doc at
  `docs/crates/erly-cluster-mutate.md`.
  **Trigger:** real consumer profile drives scope-doc
  finalization; first candidate is the rollout-tooling track
  once HCR safety lands.
- **`erly-authorization`** -- capability-tier gating for
  tier-2+ operations (read-only / mutate-safe /
  mutate-with-risk / arbitrary-code tiers). Subjects include
  `erly-cluster-mutate` and any future crate whose verbs
  cross tier boundaries. **Trigger:** likely after
  `erly-cluster-mutate` lands and a tool-builder profile
  demands "let some agents read but not mutate."
- **Async sibling adapters** (`erly-erldist-tokio`,
  `erly-dist-pool-tokio`, friends). The sans-io codecs work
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
  primitive already exists: `erly-anchor`'s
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

  Lives in `erly-sys-blocking` (and analogues in
  `erly-supervisor-blocking`) per the capability-family-shape doc, not as
  a new crate. **Trigger:** an incident-response or rollout tool
  pays the boilerplate cost across enough call sites that the
  wrapper earns its place. Until then, the primitive composition
  (manual `SysClient::suspend` + manual `Anchor::install` +
  manual `Apply` action) is the documented path; the
  doc-comments on the destructive methods point at this. Cross-
  references: `erly-anchor`'s scope doc *Public surface* for
  the `CleanupAction::Apply` variant, and the destructive-verb
  doc-comments in `erly-sys-blocking`, `erly-supervisor-blocking`,
  `erly-code-blocking`.

### dreamvm-convergence candidates

Surfaced by a read-only audit of `~/projects/dreamvm/` (a full
BEAM VM in Rust that already consumes ~39 erly crates via
path-deps) for foundation-level logic dreamvm still carries
locally that erly should own. dreamvm being a real, named
consumer is itself the forcing function several of these
previously lacked -- the tool-builder test is satisfied where an
entry names a concrete dreamvm consumer. None is a bug in erly;
all are new foundation surface. Detail lives in the audit; entries
here are ranked by value. The two clean erly-side API fills these
turned up (a server-side mutual-auth-from-PEM helper and
`poll`/`accept_with_timeout` methods on the TLS-dist types, both
already present on the plaintext tier) are tracked in
`docs/process/backlog.md` under *Cross-cutting work*, being
additions to existing crates rather than new ones.

- **`erly-decode-packet`** -- sans-io `erlang:decode_packet/3`
  grammar (`&[u8]` -> typed decoded-packet enum, all OTP packet
  types incl. the HTTP modes). Highest value: **two** independent
  dreamvm consumers need it (`dreamvm-bif-erlang/decode_packet.rs`
  and `dreamvm-bif-inet/http_parser.rs`), and erly has no packet
  decoder at all. OTP-differential-testable (ADR 0008). **Trigger:
  satisfied** (two consumers); needs a Term-construction seam so
  the parser yields a neutral enum the BIF glue maps.
- **TLS-dist default node-name-pin verifier** -- a default
  CN/SAN -> node-name verifier for the hook slot
  `erly-erldist-tls-{blocking,tokio}` already ships without a
  default impl. Named consumer: dreamvm's `cn_san_verifier.rs`
  (pure, x509-parser-based, plugs straight into the existing
  trait). Security-relevant; near-drop-in. **Trigger: satisfied**;
  only new dep is x509-parser. Lives in the existing TLS-dist
  crates (shared sans-io core), not a new crate.
- **`erly-etf-derive` + an Encode/Decode trait layer** -- erly's
  first proc-macro: the rustler-style term<->struct derive
  (`#[derive(Encode/Decode)]` + a `#[term(...)]` attribute
  grammar) over a codec-trait layer on owned `erly_etf::Term`.
  Named consumer: dreamvm-nif-derive (whose derive engine is the
  extraction source). Highest ecosystem leverage, but real
  decoupling work -- it needs the trait layer designed first and
  re-targeting off dreamvm's zero-copy heap sink. **Trigger:** the
  trait-layer *shape* is a genuinely-undecided design question
  (see *Open questions* in `plan.md`); greenlight the shape, then
  build.
- **`erly-term-hash`** -- representation-neutral, borrowed,
  spec-stable `make_hash2` / `phash2` and legacy `make_hash` /
  `phash` core, oracle-testable against OTP. Consumers:
  dreamvm-bif-erlang and `erly-dets` hash-slot-narrowed lookup;
  also anyone hashing terms for ETS/routing. **Core and ETF adapter
  shipped; consumer migrations follow.** The crate owns one iterative
  algorithm while `erly-etf` and DREAM provide structural adapters. Portable
  `RECORD_EXT` cannot recover the atom-table-index value order of a
  multi-field native record, so that shape returns a typed boundary
  and DETS retains its exact linear fallback.
- **`erly-rand`** -- OTP-sequence-exact PRNGs (exsss/exrop/exsplus/
  exs64/exs1024/exro928 + jump polynomials), sequence-compatibility
  differential-testable. Consumer: dreamvm-bif-erlang's `rand`
  BIFs. **Trigger:** near-satisfied; clean split from the Term/
  pdict state layer.
- **`erly-ez`** -- sans-io reader for OTP `.ez` application ZIP
  archives (`erl_prim_loader:archive_split/3` semantics). erly has
  zero ZIP handling today (erly-release does only `.tar.gz`).
  Consumer: dreamvm's `ez_archive.rs`. **Trigger:** a consumer
  needing `.ez` reading; caveat -- introduces a `zip` dep erly
  currently avoids.
- **epmd_module callback codec** (in `erly-epmd` or a new
  `erly-epmd-module`) -- sans-io ETF arg-builders + result-decoders
  for OTP's `epmd_module` custom-distribution callback contract
  (`register_node/3`, `address_please/3`, `port_please/2`,
  `listen_port_please/2`). Distinct layer from erly-epmd's ALIVE2
  daemon wire; erly has nothing here. Consumer: dreamvm-node's
  `epmd_dispatch.rs`. **Trigger:** a consumer implementing a custom
  epmd_module; only the codec lifts (a VM applies the MFAs).
- **Further extractable kernels (module-sized, lower priority):**
  ASN.1 PER bit-packer + a `BerTlv` model (dreamvm-bif-asn1); the
  unicode UTF codec kernel and `time`/`calendar` civil<->days<->posix
  kernel (dreamvm-bif-erlang). Each is pure but small; land as
  modules (likely in `erly-etf` or a small util crate) when a
  consumer forces one, not speculatively.
- **`dist_link_table`** -- connection-scoped link/monitor
  bookkeeping (keyed on `Pid`/`Ref`, emitting `DistMessage`
  exit/down signals), a node-support crate *above* erly-erldist's
  no-sockets codec scope. Consumer: dreamvm-distribution.
  **Trigger:** roadmap candidate -- needs a caveat review first
  (it currently sources `DistMessage` from the `-tokio` re-export,
  and may carry dreamvm-specific monitor variants).

Two known convergences are **blocked by runtime-Term coupling**,
not lack of will: `dreamvm-etf`'s in-place codec over the VM's
tagged term duplicates `erly-etf`'s wire codec, and
`dreamvm-term`'s `Ord`/`cmp_equiv_eq` duplicates
`erly_etf::compare_terms`. Both operate on dreamvm's runtime term
(narrow-Term boxing, off-heap regions, GC roots), so neither is a
mechanical switch; revisit only if a Term-abstraction seam that
avoids the conversion cost emerges.

### Application-tier candidates

- **`erly-rollout`** -- safe staged deployment orchestration.
  Inputs: cluster snapshot, candidate release, intended HCR plan.
  Outputs: stage-by-stage execution with verification gates.
  Consumes `erly-cluster-mutate`, `erly-anchor`, and
  `erly-cluster-fanout`. The apex consumer of the foundation
  stack. **Trigger:** when deployment work becomes a forcing
  function for a real consumer profile.
- **Live-family extensions and candidates.**
  `erly-crashdump-trigger` (safe trigger + capture for remote
  crash dumps; result feeds through `erly-crashdump`) is a
  candidate; `erly-beam-disasm` (ready (v0.1)) decodes the `Code`
  chunk that `erly-beam-format` exposes as raw bytes;
  `erly-elixir-spec` is a candidate sibling of `erly-spec`
  on the Elixir side once `erly-elixir-dbgi` lands.
- **`erly-cover-analyze`** -- coverage diff / delta / baseline
  comparison / per-PR attribution over snapshots. Distinct domain
  from rendering: this computes "what newly executed since the
  baseline," trend analysis, canary-promote gates. Consumes
  `erly-cover-blocking` snapshots. **Trigger:** a consumer doing a
  canary-promote or PR-coverage gate, where the diff shape
  stabilises across two or more such tools (see `erly-cover-blocking`
  open question 7).

## Phase 9.5: capability triplet (carve-out)

The static parsers in phase 9 read what BEAM tools wrote.
Phase 9.5 covers the dual: typed wrappers around live-node
queries and triggers. Each crate composes `erly-rpc` and
`erly-erldist-blocking` for the wire layer and surfaces
BEAM-aware semantics on top -- typed argument shapes, typed
result values, safety guardrails (match limits, time bounds,
automatic cleanup on consumer disconnect), and recipe-style
APIs where the underlying BIFs are easy to misuse.

Per ADR 0017 (broadened by ADR 0029), BIF-query wrappers in
this group ship as a **sans-io codec crate + `-blocking` +
`-tokio` triplet**. The sans-io crate owns the wire encoders /
decoders, typed reply shapes, and typed error enum; the
runtime-suffixed siblings own the connection-driving client.
Pattern preserves the sans-io property of consumers like
`erly-cluster` by construction at the dep-graph level.
Lifecycle-oriented `-blocking` crates (`erly-trace-blocking`,
`erly-msacc-blocking`, `erly-anchor`, `erly-cover-blocking`)
stay single-crate per ADR 0017's "split when the seam is
load-bearing" rule.

Shipped triplets and single-crate lifecycle wrappers are listed
in the *Foundations laid* section below. Scope docs at
`docs/crates/erly-<name>.md`,
`docs/crates/erly-<name>-blocking.md`, and (when present)
`docs/crates/erly-<name>-tokio.md`.

Three further ADR-0017 pairs are queued by the tool-builder
wishlist sweep (consumer profile: a downstream erly-node operator tool):
`erly-code` + `erly-code-blocking` (code-server
reads + purge mutations), `erly-port-info` + `erly-port-info-blocking`
(port enumeration and per-port info), and `erly-file` +
`erly-file-blocking` (file:read_file / list_dir / read_file_info).
Two existing pairs widen to absorb destructive verbs in the same
sweep: `erly-sys` + `erly-sys-blocking` gains `sys:suspend/1` and
`sys:resume/1`; `erly-supervisor` + `erly-supervisor-blocking` gains
`supervisor:restart_child/2`, `terminate_child/2`, and
`delete_child/2`. The pre-existing scope-doc framing that
reserved `erly-sys-control` / `erly-supervisor-control`
siblings for the mutating verbs is collapsed: mutations land in
the existing read-only -blocking crates. Future tier-based crate
feature flags can carve a read-only-by-construction subset if a
consumer profile surfaces; not earned at v0.1.

The `erly-code` purge surface is the BIF-family substrate the
future `erly-cluster-mutate` umbrella will compose alongside
other mutating BIF families (see *Future foundation work*
below); the pair lands first as the focused crate, the umbrella
later as the cross-family orchestration.

**`BlockingClient<A, E>` / `BlockingError` in `erly-rpc-blocking` -- the shared `-blocking` client base. Built.** (Absorbed from `erly-rpc-live` per ADR 0032.)
A survey of the 21 `-blocking` crates found 19 shared a byte-identical
client core: the struct (`adapter: A`, `rpc: Rpc`,
`peer_info: PeerInfo`, `rpc_timeout`), the `connect` /
`with_adapter` / `peer` / `close` constructors, and the send +
`drive` round-trip plumbing -- differing only in the per-crate typed
error. The base hosts a `BlockingClient<A, E>` core generic over a
`BlockingError` trait (`from_connect` / `from_adapter` /
`from_rpc_timeout` / `from_node_down`), so each crate keeps its own
typed error while the duplicated plumbing lives once. `erly-cover-blocking`
(borrow-based) and the `TraceSession` / `CoverSession` lifecycle
wrappers stay separate; the connection half is what factors. The base
drives over both `DistConnection` and `erly-node-blocking`'s `NodePeerHandle`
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
- **Phase 1 -- identity foundation.** `erly-symbols` is the
  single layer-1 crate; everything depends on it.
- **Phase 2 -- BEAM format readers.** `erly-etf`,
  `erly-beam-format`, `erly-erl-ast`, `erly-cookie`,
  `erly-boot-script`.
- **Phase 3 -- wire protocol (sans-io).** `erly-epmd`,
  the initial narrow `erly-erldist`, and the initial narrow
  `erly-rpc`. The protocol-stack widening lands as Wave 1 of
  the buildout above.
- **Phase 4 -- protocol adapters.** `erly-epmd-blocking` and
  the initial narrow `erly-erldist-blocking`. Async siblings
  remain deferred per ADR 0002.
- **Phase 5 -- first validation app.** `erly-cluster` (initial
  narrow scope). Cluster-tier widening continues in the
  buildout's Wave 2.
- **Phase 6 -- HCR safety primitives.** `erly-spec`,
  `erly-beam-diff`, `erly-appup`, `erly-relup`,
  `erly-release`. `erly-erl-rewrite` lands in the buildout's
  Wave 3.
- **Phase 6.5 -- shared substrate.** `erly-erl-term` factored
  out for sys.config / rebar.lock / cprof consumers.
- **Phase 7 -- HCR safety analyzer.** `erly-code-server-model`.
  The HCR safety analyzer (a downstream tool) consumes erly's
  foundational inputs; the analyzer itself is downstream and
  not part of erly's scope.
- **Phase 7.5 -- focused-toolbox follow-on.**
  `erly-app-resource`, `erly-crashdump`.
- **Phase 8 -- source analysis foundations.** `erly-source`,
  `erly-project`, `erly-gleam-cache`, `erly-core-erlang`,
  `erly-behaviours`, `erly-edoc`, `erly-exdoc`,
  `erly-project-lock`. Elixir AST split: `erly-elixir-quoted`
  (source-text) and `erly-elixir-dbgi` (compiled) anticipated
  per their scope docs. **Consumer now concrete:**
  `erly-cover-blocking`'s form-patch path reads Elixir line coverage
  today via the peer-side `elixir_erl:debug_info(erlang_v1, ...)`
  backend conversion (no `-dbgi`/`-quoted` needed for line
  coverage), but Elixir *branch* reverse-mapping (synthetic line
  -> Elixir source position) is deferred precisely because it
  needs `erly-elixir-dbgi` + `erly-elixir-quoted` + a join
  layer. **Trigger:** schedule the build when Elixir branch
  reverse-mapping (or another Elixir-AST consumer such as
  `erly-elixir-spec`) is pulled into active work.
- **Phase 9 -- format coverage, forensics, observability.**
  `erly-trace-events`, `erly-config`, `erly-dets`,
  `erly-ets-snapshot`, `erly-disk-log`, `erly-mnesia`,
  `erly-ttb`, `erly-tracer-client`, `erly-fprof`,
  `erly-eprof`, `erly-cprof`, `erly-project-probe`,
  `erly-cover`, `erly-msacc`, `erly-instrument`,
  `erly-dialect`.
- **Phase 9.5 -- live runtime adapters.** Blocking profiler
  adapters: `erly-cprof-blocking`, `erly-eprof-blocking`,
  `erly-fprof-blocking`, `erly-msacc-blocking`,
  `erly-instrument-blocking`, `erly-trace-blocking`. ADR-0017
  sans-io / -blocking pairs (shipped):
  `erly-process-info`(+live), `erly-system-info`(+live),
  `erly-app-runtime`(+live), `erly-pg`(+live),
  `erly-global`(+live), `erly-net-kernel`(+blocking),
  `erly-supervisor`(+live), `erly-persistent-term`(+blocking),
  `erly-sys`(+live).
- **Phase 10 -- static analysis (partial).**
  `erly-childspec`, `erly-types`, `erly-spec-lower`,
  `erly-types-stdlib`. `erly-typesig`, `erly-dataflow`,
  `erly-rules`, `erly-checker` remain anticipated.
  `erly-childspec` was built as a focused extractor of supervisor
  child specs from `supervisor:init/1` over `erly-core-erlang`
  cerl, surfacing each child's `{id, start MFA, restart, shutdown,
  type, modules}` as typed values. Named consumers: tooling that
  needs to know which modules are child-spec'd (dead-code analysis,
  cross-module dependency analysis). Boundary vs `erly-behaviours`
  (which records *which* modules are supervisors): `erly-childspec`
  is the deeper, init/1-return-shape analysis, ADR 0010
  oracle-inheriting view crate. Downstream analysis
  consumers (diagnostics, callgraph, xref) are not part of
  erly's scope.

### Per-crate at-a-glance

Tier numbers below are planning estimates. The authoritative
layer map lives in `crates/xtask/src/main.rs` and is updated
when the crate actually lands. Scope docs at
`docs/crates/<name>.md` carry the design contract.

| Crate                          | Tier | Phase | Status |
| ------------------------------ | ---- | ----- | ------ |
| `erly-symbols`                | 1    | 1     | ready (v0.1) |
| `erly-etf`                    | 2    | 2     | ready (v0.1) |
| `erly-packet`                 | 2    | 2     | ready (v0.1) |
| `erly-beam-format`            | 2    | 2     | ready (v0.1) |
| `erly-erl-ast`                | 2    | 2     | ready (v0.1) |
| `erly-cookie`                 | 2    | 2     | ready (v0.1) |
| `erly-boot-script`            | 2    | 2     | ready (v0.1) |
| `erly-epmd`                   | 3    | 3     | ready (v0.1) |
| `erly-erldist`                | 4    | 3     | ready (v0.1) |
| `erly-rpc`                    | 4    | 3     | ready (v0.1) |
| `erly-dist-pool-types`        | 4    | 1.5   | ready (v0.1) |
| `erly-epmd-blocking`          | 5    | 4     | ready (v0.1) |
| `erly-epmd-tokio`             | 5    | 2     | ready (v0.1) |
| `erly-epmd-host-core`         | 4    | 4     | ready (v0.1) |
| `erly-epmd-host-tokio`        | 5    | 2     | ready (v0.1) |
| `erly-erldist-tokio`          | 5    | 2     | ready (v0.1) |
| `erly-erldist-tls-tokio`      | 5    | 2     | ready (v0.1) |
| `erly-erldist-quic`           | 5    | 2     | ready (v0.1) |
| `erly-rpc-tokio`              | 5    | 2     | ready (v0.1) |
| `erly-erldist-blocking`       | 5    | 4     | ready (v0.1) |
| `erly-erldist-tls-blocking`   | 5    | 4     | ready (v0.1) |
| `erly-cluster`                | 6    | 5     | ready (v0.1) |
| `erly-cluster-strategy`       | 6    | 5     | ready (v0.1) |
| `erly-dist-pool-blocking`     | 6    | 5     | ready (v0.1) |
| `erly-dist-pool-tokio`        | 6    | 3     | ready (v0.1) |
| `erly-anchor`                 | 6    | 5     | ready (v0.1) |
| `erly-anchor-tokio`           | 7    | 5     | ready (v0.1) |
| `erly_companion` (Erlang lib) | --   | 5     | ready (v0.1) | (peer-side `.erl` source shipped via `erly-companion-beams`) |
| `erly-cluster-blocking`       | 7    | 5     | ready (v0.1) |
| `erly-cluster-fanout`         | 7    | 5     | ready (v0.1) |
| `erly-node-substrate`         | 6    | 4.7   | ready (v0.1, NodeSubstrate seam, ADR 0034) |
| `erly-node-blocking`          | 7    | 5     | ready (v0.1) |
| `erly-node-tokio`             | 7    | 6     | ready (v0.1) |
| `erly-file-host-{core,blocking,tokio}` | 8 | 4.8 | ready (v0.1) |
| `erly-app-control-{blocking,tokio}` | 8 | 8   | anticipated (application:load/start/stop host; sibling of erly-app-runtime codec) |
| `erly-genserver-{core,blocking,tokio}` | 8 | 5,7 | ready (v0.1) |
| `erly-supervisor-host-{core,blocking,tokio}` | 8 | 5,7 | ready (v0.1) |
| `erly-pg-host-{core,blocking,tokio}` | 8 | 8     | ready (v0.1) |
| `erly-erpc-host-{blocking,tokio}` | 8 | 8    | ready (v0.1) |
| `erly-global-host-{core,blocking,tokio}` | 8 | 9 | ready (v0.1) |
| `erly-code-host-{core,blocking,tokio}` | 8 | 8 | ready (v0.1) |
| `erly-io-host-{core,blocking,tokio}` | 8 | 9   | ready (v0.1) |
| `erly-cover-blocking`             | 7    | 5     | ready (v0.1) |
| `erly-cluster-tokio`          | 7    | 4     | ready (v0.1) |
| `erly-cover-tokio`            | 7    | 4     | ready (v0.1) |
| `erly-cover-types`            | 4    | 9     | ready (v0.1) |
| `erly-erl-rewrite`            | 3    | 6     | ready (v0.1) |
| `erly-spec`                   | 3    | 6     | ready (v0.1) |
| `erly-beam-diff`              | 3    | 6     | ready (v0.1) |
| `erly-appup`                  | 3    | 6     | ready (v0.1) |
| `erly-dialect`                | 3    | 9.5   | ready (v0.1) |
| `erly-relup`                  | 3    | 6     | ready (v0.1) |
| `erly-release`                | 3    | 6     | ready (v0.1) |
| `erly-erl-term`               | 2    | 6.5   | ready (v0.1) |
| `erly-ei-term`                | 2    | 6.5   | ready (v0.1) |
| `erly-ei-print`               | 2    | 6.5   | ready (v0.1) |
| `erly-code-server-model`      | 5    | 7     | ready (v0.1) |
| `erly-source`                 | 2    | 8     | ready (v0.1) |
| `erly-project`                | 3    | 8     | ready (v0.1) |
| `erly-app-resource`           | 3    | 7.5   | ready (v0.1) |
| `erly-gleam-cache`            | 2    | 8     | ready (v0.1) |
| `erly-core-erlang`            | 3    | 8     | ready (v0.1) |
| `erly-behaviours`             | 4    | 8     | ready (v0.1) |
| `erly-edoc`                   | 3    | 8     | ready (v0.1) |
| `erly-exdoc`                  | 3    | 8     | ready (v0.1) |
| `erly-elixir-quoted`          | 3    | 8     | ready (v0.1) |
| `erly-elixir-dbgi`            | 2    | 8     | ready (v0.1) |
| `erly-elixir-spec`            | 3    | 8     | ready (v0.1) |
| `erly-project-lock`           | 4    | 8     | ready (v0.1) |
| `erly-crashdump`              | 3    | 7.5   | ready (v0.1) |
| `erly-crashdump-encode`       | 3    | 7.5   | ready (v0.1) |
| `erly-crashdump-trigger`      | 5    | 9.5   | candidate |
| `erly-trace-events`           | 3    | 9     | ready (v0.1) |
| `erly-config`                 | 3    | 9     | ready (v0.1) |
| `erly-dets`                   | 2    | 9     | ready (v0.1) |
| `erly-ets-snapshot`           | 3    | 9     | ready (v0.1) |
| `erly-disk-log`               | 2    | 9     | ready (v0.1) |
| `erly-mnesia`                 | 3    | 9     | ready (v0.1) |
| `erly-ttb`                    | 4    | 9     | ready (v0.1) |
| `erly-fprof`                  | 3    | 9     | ready (v0.1) |
| `erly-tracer-client`          | 4    | 9     | ready (v0.1) |
| `erly-eprof`                  | 3    | 9     | ready (v0.1) |
| `erly-cprof`                  | 3    | 9     | ready (v0.1) |
| `erly-project-probe`          | 4    | 9     | ready (v0.1) |
| `erly-cover`                  | 3    | 9     | ready (v0.1) |
| `erly-app-src`                | --   | 9     | declined |
| `erly-beam-disasm`            | 3    | 9     | ready (v0.1) |
| `erly-msacc`                  | 3    | 9     | ready (v0.1) |
| `erly-instrument`             | 3    | 9     | ready (v0.1) |
| `erly-rpc-blocking` (+ `BlockingClient`)| 5    | 9.5   | ready (v0.1) |
| `erly-cprof-blocking`             | 5    | 9.5   | ready (v0.1) |
| `erly-eprof-blocking`             | 5    | 9.5   | ready (v0.1) |
| `erly-fprof-blocking`         | 5    | 9.5   | ready (v0.1) |
| `erly-msacc-blocking`         | 5    | 9.5   | ready (v0.1) |
| `erly-msacc-tokio`            | 5    | 4     | ready (v0.1) |
| `erly-instrument-blocking`    | 5    | 9.5   | ready (v0.1) |
| `erly-instrument-tokio`       | 5    | 4     | ready (v0.1) |
| `erly-trace-blocking`         | 5    | 9.5   | ready (v0.1) |
| `erly-trace-tokio`            | 5    | 4     | ready (v0.1) |
| `erly-cprof-tokio`            | 5    | 4     | ready (v0.1) |
| `erly-eprof-tokio`            | 5    | 4     | ready (v0.1) |
| `erly-process-info` + `-blocking` | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `erly-process-info-tokio`         | 5    | 4     | ready (v0.1) |
| `erly-system-info` + `-blocking`  | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `erly-app-runtime` + `-blocking`  | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `erly-pg` + `-blocking`           | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `erly-global` + `-blocking`       | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `erly-net-kernel` + `-blocking` | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `erly-net-kernel-tokio`         | 5    | 4     | ready (v0.1) |
| `erly-supervisor` + `-blocking`   | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `erly-persistent-term` + `-blocking` | 4+5 | 9.5  | ready (v0.1, ADR 0017 pair) |
| `erly-sys` + `-blocking`          | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `erly-sys-tokio`                 | 5    | 4     | ready (v0.1) |
| `erly-inet-opts`                 | 3    | 4     | ready (v0.1) |
| `erly-port-info` + `-blocking`    | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `erly-code` + `-blocking`         | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `erly-code-tokio`                 | 5    | 4     | ready (v0.1) |
| `erly-file` + `-{blocking,tokio}` | 4+5  | 9.5   | ready (v0.1, ADR 0017 pair) |
| `erly-childspec`              | 5    | 10    | ready (v0.1) |
| `erly-types`                  | 2    | 10    | ready (v0.1) |
| `erly-spec-lower`             | 4    | 10    | ready (v0.1) |
| `erly-types-stdlib`           | 3    | 10    | ready (v0.1) |
| `erly-ir`                     | 4    | 10    | anticipated |
| `erly-typesig` ...            | 5+   | 10    | anticipated |
| `erly-cluster-mutate`         | 6    | --    | ready (v0.1) |
| `erly-authorization`          | 6    | --    | anticipated |
| `erly-rollout`                | 9    | 11    | anticipated |

Pair rows (`+ -blocking`) are ADR-0017 sans-io / `-blocking`
pairs (broadened by ADR 0029 to triplets when a `-tokio` sibling
ships): the bare-named crate is the sans-io codec, the suffixed
sibling is the runtime-driving client. The pair is the planning
unit; tracking them as separate rows would double the table
without adding signal.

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
  `-tokio`) are separate crates rather than features on their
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

- **Salsa adapters.** Per ADR 0003, `erly-<base>-salsa`
  adapter crates land when an incremental consumer demands
  them. **No such consumer is in view:** the analysis
  substrate (`docs/design/04-analysis-substrate.md`) is
  salsa-free by design, and the analyzer that would have been
  the consumer is going salsa-free too (its incrementality is
  content-hash caching + explicit dependency edges, not
  salsa). ADR 0003 stays valid -- foundations are salsa-free
  regardless -- but the anticipated `-salsa` adapters
  (`erly-beam-format-salsa`, `erly-source-salsa`,
  `erly-erl-ast-salsa`) are not being built; salsa stays out
  of the workspace. If a future incremental consumer surfaces,
  the adapters land then.
- **Test infrastructure.** `erly-fixtures` (build-time
  xtask) compiles real Erlang / Elixir / Gleam sources to
  BEAMs and captures real ETF blobs and dist sessions, then
  commits the bytes. `erly-otp-harness` (test-only) spins
  up an ephemeral epmd + erl pair for the phase-9.5 realotp
  suites. See `docs/crates/erly-otp-harness.md`.
- **Multi-OTP fixture support.** Several crates defer
  fixtures against OTP versions other than the pinned
  `mise.toml` version. The blocker is xtask infrastructure
  that regenerates version-tagged fixture sets on demand
  (`cargo xtask gen-<crate>-fixtures --otp 26`).
- **LSP.** Not on the roadmap. If a erly LSP server emerges,
  it pulls on the static analysis pipeline and is itself
  application-tier; we will reach for `lsp-server` and
  `lsp-types` directly rather than building LSP framework
  primitives.

## Open questions

Decisions not yet made; each becomes an ADR or scope-doc
commitment when the relevant work begins.

1. **`erly-rpc` shape (widened).** The Wave 1 widening adds
   `erpc_call`, `server_call`, the direct `gen_server_call`
   shape, and cancellation. Final API surface decides at scope-
   doc finalization.
2. ~~**Set-theoretic lattice ownership.**~~ **Resolved
   (ADR 0027).** Copy the *algorithm* from a prior-art salsa-coupled
   lattice, replace its salsa interner with a self-contained arena BDD-manager
   (`Type` = `Copy` index into an explicit `TypeCtx`), ship as
   erly's own crate. No shared crate; the two diverge. Driven
   by both ADR 0003 (salsa-free foundations) and hot-path
   performance. See `docs/crates/erly-types.md` and
   `docs/design/04-analysis-substrate.md`.
3. ~~**Async adapter shape.**~~ **Resolved (ADR 0028).** Single
   `AsyncAdapter` / `LocalAsyncAdapter` pair defined in
   `erly-erldist` via `trait-variant`. Multiple tokio-tier clients
   consume it. The approach described in the original question
   (single `AsyncAdapter` re-exported from `erly-erldist`) was
   adopted.
4. **Authorization seam.** Where does the capability gate
   live -- on the `Session` method, on the underlying verb,
   on a wrapping `AuthorizedSession`? Needs at least one
   subject crate (`erly-cluster-mutate`) in hand to nail
   down.

### Resolved (kept for the audit trail)

- ~~Atom interner shape.~~ Resolved phase 1: `Arc<str>` backed,
  no global interner. See `docs/crates/erly-symbols.md`.
- ~~`Pid` ergonomics.~~ Resolved phase 1: private fields, smart
  constructors with typed `ConstructionError`. See
  `docs/crates/erly-symbols.md`.
- ~~Differential test harness portability.~~ Resolved by
  ADR 0008: oracles are committed files; OTP is needed only
  for regeneration.
- ~~Downstream diagnostic model vs LSP types.~~ Resolved at scope-doc
  time (phase 10): erly-native shape. LSP projection deferred
  to a future bridge crate. The diagnostic model lives
  downstream as an analysis consumer.
- ~~Cluster crate granularity.~~ Resolved by Wave 2 widening:
  `erly-cluster` stays single crate with submodules;
  fan-out and pool concerns split into their own crates
  (`erly-cluster-fanout`, `erly-dist-pool-blocking`).

## When to revisit this doc

- After each wave or phase ships, update the status column
  and tighten the next item's scope based on what we learned.
- When a new application is proposed, add its dependencies as
  anticipated entries and reorder the queue if it changes
  priorities.
- When an open question gets answered, link the answering
  ADR or scope doc and remove it from the list.

---

## Concurrency buildout

Per ADR 0028-0032 (+ ADR 0034). Foundation buildout is complete; the
concurrency direction is in flight, with Waves 0-4 shipped and the
host tier (Waves 5/7/8/9) the remaining major work. Master strategy:
`06-concurrency-direction.md`. Detailed wave descriptions follow below.

**substrate-seam prerequisite ordering (ADR 0034).** The host tier (Waves 5 / 7 /
8 / 9) is generic over a `NodeSubstrate` trait, not bound to concrete
`erly-node`, so a bring-your-own-runtime consumer (the consumer, a Rust BEAM VM)
can consume the OTP-service host logic. Two items are pulled forward
ahead of the host fleet because they are on the consumer's critical path:

- **Wave 4.7 (Wave-5 prerequisite) -- the `NodeSubstrate` seam.** New
  sans-io trait crate `erly-node-substrate` + `impl` for
  `erly-node-blocking` + a de-risking spike, landing *before* the first
  OTP-service host. See ADR 0034.
- **Wave 4.8 -- `erly-file-host` (near-term a BYO-substrate runtime unblocker).** The local
  `prim_file` / `file_server_2` host that `application:load` ->
  `file:consult` needs; `erly-file` today is codec + `-blocking` client
  only. Depends only on the shipped `erly-file` codec + the seam.

Every host crate in Waves 5 / 7 / 8 / 9 below MUST be generic over
`NodeSubstrate` (anti-relapse obligation, ADR 0034; pre-1.0 / no
backcompat). Already-built hosts are retrofit onto the trait as part of
Wave 4.7.

| Wave | New crates | Renames | Notes |
|---|---|---|---|
| 0 | 0 | 0 | Docs only (this doc) |
| 1 | 0 | ~22 | Pure rename sweep per ADR 0032 (21 `-live` crates + `erly-dist-pool` + `erly-node`; `erly-rpc-live` absorbed into `erly-rpc-blocking` -- done) |
| 2 | 4 | 0 | Async adapter + EPMD + RPC |
| 3 | 1-2 | 0 | Async pool |
| 4 | ~17 | 0 | Async clients |
| 4.7 | 1 | 0 | **NodeSubstrate seam** (`erly-node-substrate` + Node impl + spike); Wave-5 prerequisite, ADR 0034 |
| 4.8 | 1 (pair) | 0 | **`erly-file-host-{blocking,tokio}`** -- near-term a BYO-substrate runtime unblocker (`prim_file`/`file_server_2`) |
| 5 | 2 | 0 | Host tier 1 (blocking) -- **generic over `NodeSubstrate`** |
| 6 | 1 | 0 | Async node rewrite |
| 7 | 2 | 0 | Host tier 1 (tokio) -- **generic over `NodeSubstrate`** |
| 8 | 6+ | 0 | Host tier 2 (both runtimes) -- generic over `NodeSubstrate`; `erly-app-control` sequenced here |
| 9 | 6 | 0 | Host tier 3 (both runtimes) -- generic over `NodeSubstrate` |
| 10 | 0-3 | 0 | Deferred opportunistic |

### Wave 0 -- docs (complete)

Stewardship updates, ADRs 0028-0032, design docs 06-08 + glossary.
No code changes.

### Wave 1 -- naming sweep (complete)

No new crates. Rename per ADR 0032. Every `-live` crate
already has a sans-io codec sibling; the sweep is pure rename.

Renames:
- `erly-dist-pool` -> `erly-dist-pool-blocking`
- `erly-node` -> `erly-node-blocking`
- Every `erly-*-live` -> `erly-*-blocking`.

Special case (done): `erly-rpc-live` was **absorbed into**
the existing `erly-rpc-blocking` (the synchronous RPC driver).
`LiveClient<A, E>` moved into `erly-rpc-blocking` and renamed
to `BlockingClient<A, E>`; `LiveError` renamed to
`BlockingError`; `erly-rpc-live` deleted. See ADR 0032 caveat.

### Wave 1.5 -- shared pool types (complete)

**`erly-dist-pool-types`** (layer 4, sans-io). Holds
`PoolConfig`, `PoolEvent`, `PeerDownReason`, `PeerSnapshot`,
`PeerState`, `ReconnectPolicy`, `FanOutResult`, `FanOutError`,
`SkipReason`, `PoolError`, `ConnectError`, `ShutdownResult`.
Extracted so the blocking and tokio pool crates are siblings
rather than one depending on the other for shared type
definitions.

### Wave 2 -- async adapter tier (complete)

Four new crates + harness surface:

- **`erly-epmd-tokio`** -- tokio EPMD client.
- **`erly-erldist-tokio`** -- tokio `AsyncAdapter` generic over
  `S: AsyncRead + AsyncWrite + Unpin + Send` (default
  `tokio::net::TcpStream`). Inherits the differential oracle
  of `erly-erldist` per ADR 0016.
- **`erly-erldist-tls-tokio`** -- TLS variant using
  `tokio-rustls`, generic over the underlying stream `S`
  (default `TcpStream`).
- **`erly-rpc-tokio`** -- async RPC driver; per-peer background
  task driving `Rpc::on_event`.
- **`erly-otp-harness`** async surface -- `MockAsyncAdapter`
  behind a `mock-tokio` feature (not a new crate).

### Wave 3 -- async pool tier (complete)

- **`erly-dist-pool-tokio`** -- task-per-peer pool over
  `AsyncAdapter`. Public API mirrors `erly-dist-pool-blocking`.
  Cancellation-safe across all public APIs.
- **`erly-dist-pool-tokio-local`** (deferred; see Wave 10) --
  single-threaded variant for `LocalSet` / per-core consumers.

### Wave 4 -- async capability client tier (complete)

For every capability codec, add a `-tokio` client (one per
existing blocking sibling). Mechanical; parallelisable across
agents.

Landed: `erly-supervisor-tokio`, `erly-pg-tokio`, `erly-global-tokio`,
`erly-app-runtime-tokio`, `erly-net-kernel-tokio`, `erly-cluster-tokio`,
`erly-code-tokio`, `erly-process-info-tokio`, `erly-system-info-tokio`,
`erly-msacc-tokio`, `erly-persistent-term-tokio`, `erly-instrument-tokio`,
`erly-trace-tokio`, `erly-cprof-tokio`, `erly-fprof-tokio`.

All Wave 4 tokio capability clients have shipped; the "Remaining"
list is empty. (`erly-statistics-tokio` was never started -- no
`erly-statistics` codec crate exists and no scope doc was ever
filed for it.)

### Wave 4.7 -- NodeSubstrate seam (Wave-5 prerequisite, ADR 0034) (complete)

Lands before any OTP-service host. ADR 0034 amends ADR 0031: host logic
is generic over a `NodeSubstrate` trait (sans-io applied to the process
substrate -- non-blocking ops only, all waiting driver-supplied), so one
host serves `erly-node-blocking`, `erly-node-tokio`, and a BYO
cooperative scheduler .

- **`erly-node-substrate`** (new, sans-io trait crate, layer 6). The
  `NodeSubstrate` trait + associated types + the `SendTarget` /
  `GenCallEnvelope` value types. Scope doc:
  `docs/crates/erly-node-substrate.md`.
- `impl NodeSubstrate for Node` in `erly-node-blocking` (thin).
- A de-risking spike: one trivial gen_server host driven by both
  `erly-node-blocking` and a minimal foreign-scheduler stub, unchanged.

### Wave 4.8 -- erly-file-host (near-term a BYO-substrate runtime unblocker) (complete)

The local `prim_file` / `file_server_2` host that `application:load` ->
`file:consult` of a `.app` needs; `erly-file` today is codec +
`-blocking` *client* only. Generic over `NodeSubstrate`; depends only on
the shipped `erly-file` codec + the Wave-4.7 seam.

- **`erly-file-host-{blocking,tokio}`** -- scope doc
  `docs/crates/erly-file-host.md`.

The mutating application-lifecycle host **`erly-app-control`**
(`application:load/start/stop`, `ensure_all_started`; the sibling of the
query-only `erly-app-runtime` codec) is sequenced later in the host tier;
scope doc `docs/crates/erly-app-control.md`.

### Wave 5 -- host tier 1 (blocking) (complete)

Generic over `NodeSubstrate` (Wave 4.7 / ADR 0034); `erly-node-blocking`
is one `impl NodeSubstrate` they target -- NOT a concrete `&mut Node`
bound. Surfaces Node API extensions (handler registration, sys-message
routing, `spawn_local_named`, timers) onto both `erly-node-blocking` and
the trait; the API surface stabilises here before the tokio node
rewrite.

- **`erly-genserver-blocking`** -- gen_server callback model.
  Trait `init` / `handle_call` / `handle_cast` / `handle_info`
  / `terminate`. Routes incoming gen_call envelopes; replies
  via `reply_gen_call`. Includes `spawn_genserver` helper.
- **`erly-supervisor-host-blocking`** -- local supervisor tree
  on top of `erly-node-blocking`. Restart strategies,
  intensity, child types, shutdown timeouts.

### Wave 6 -- `erly-node-tokio` (complete)

Tokio implementation of the Mode-A / Mode-B / Mode-C Rust-side
BEAM node. Written as a rewrite (not a port): `erly-node-blocking`
uses `Rc<RefCell<NodeCore>>` (it's `!Send`); `erly-node-tokio`
uses `Arc<tokio::sync::Mutex<NodeCore>>`. Choice was made against
the API surface settled in Wave 5. Status: `ready (v0.1)`.

### Wave 7 -- host tier 1 (tokio) (complete)

- **`erly-genserver-tokio`** -- same callback model as the
  blocking sibling against `erly-node-tokio`. Status: `ready (v0.1)`.
- **`erly-supervisor-host-tokio`** -- same restart machinery
  against `erly-node-tokio`. Status: `ready (v0.1)`.

### Wave 8 -- host tier 2 (both runtimes)

- **`erly-pg-host-{blocking,tokio}`** -- local pg scope
  participant; implements OTP's modern `pg` protocol (CRDT-style
  broadcast; scope doc pins OTP version range, the protocol
  changed in OTP 23).
- **`erly-erpc-host-{blocking,tokio}`** -- incoming erpc spawn
  requests; alias-reply pattern, reply-mode flags.
- **`erly-code-host-{blocking,tokio}`** -- respond to peer-side
  `code:which_module_is_loaded`, `code:get_object_code`,
  `code:load_module` etc.

### Wave 9 -- host tier 3 (both runtimes)

- **`erly-global-host-{blocking,tokio}`** -- local participation
  in the `global` name registry (lock-set protocol; substantially
  heavier than pg).
- **`erly-io-host-{blocking,tokio}`** -- handle io_protocol
  messages targeting our group leader.

A `net_kernel` host was previously listed here; it was deleted as
shapeless (see `docs/by-design.md` "Why isn't there an
`erly-net-kernel-host` crate?"). The earned-when-needed shape
(custom-reply generation, `allowed/0` policy) is a future host with
real responsibilities, not the original 1:1 typed-event filter.

### Wave 10 -- opportunistic / deferred

Items from above with deferred-with-trigger status:
- `erly-dist-pool-tokio` `Multiplexed` layout (trigger: workload
  demonstrating `TaskPerPeer` overhead dominance).
- `erly-dist-pool-tokio` `tokio-console` integration (behind a
  `console` feature; trigger: consumer debuggability need).
- `erly-dist-pool-tokio-local` single-threaded variant (trigger:
  consumer needs `LocalSet` / per-core architecture).

### Sequencing constraints

- Wave 0 lands first (docs / direction).
- Wave 1 (rename sweep) is mechanical; can be parallelised
  across agents.
- Wave 2 requires `erly-erldist`'s `AsyncAdapter` trait to land
  (included in Wave 2).
- Waves 3 and 4 run mostly in parallel after Wave 2.
- Wave 5 requires Wave 1 settled (`erly-node-blocking` renamed)
  and surfaces Node API extensions.
- Wave 6 (`erly-node-tokio` rewrite) requires Wave 5's API
  surface to be stable.
- Wave 7 requires Wave 6.
- Waves 8 and 9 require Waves 5-7.
- Wave 10 is opportunistic; revisit when triggers fire.
