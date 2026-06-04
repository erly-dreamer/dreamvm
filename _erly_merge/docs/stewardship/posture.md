# Project posture

What erly is, who it is for, and the disciplines that keep it
that way.

## What erly is

A composable toolbox of Rust crates for the BEAM and BEAM-based
languages. Each crate is small, focused, and ready to be reached
for in production-like scenarios within its declared scope. The
crates compose: identity types flow without conversion noise,
foundation crates do not impose runtime or framework choices on
their consumers, and the layer rule keeps dependency direction
honest.

The toolbox has tiers. Foundation crates handle the BEAM file
formats (`erly-beam-format`, `erly-etf`) and identity types
(`erly-symbols`). Protocol crates handle wire shapes
(`erly-epmd`, `erly-erldist`, `erly-rpc`, `erly-cookie`) as
sans-io state machines. Source-tooling crates parse and analyse
source-language artefacts. Adapter crates wire foundations into
runtime concerns (sync, threaded, async, salsa). Application
crates sit on top.

This is design-first work. Load-bearing decisions land as ADRs
in `../decisions/` before they land in code.

## Audience and identity

Erly is the **production-grade Rust toolbox for BEAM tool
builders and service developers.** That sentence is the
load-bearing identity, and it shapes who we serve and how we
say no.

**Primary audience: tool builders and long-running Rust-side
services that participate as BEAM cluster peers.** People
writing static analysers, deployment systems, observability
agents, language servers, forensic tools, refactoring engines,
custom dashboards, custom RPC clients -- and people writing
long-running Rust-side services that participate as BEAM cluster
peers: distributed caches, orchestration controllers, Rust-side
OTP-equivalent applications. The same foundation crates underpin
a short-lived analyser invocation and a long-running OTP-connected
service; the toolbox does not assume one shape over the other.
Both are first-class users; everything else follows from serving
them well. See `docs/design/00-overview.md` ("Future direction: the
generic/analysis split") for the crate-family split that this
audience framing anticipates.

**Secondary audiences served via the tools and services others
build:**

- *Operators and SREs* who run BEAM clusters and want better
  introspection, deployment safety, and forensic tools.
- *Language implementers* building new BEAM-targeting languages
  who need to read and write BEAM artefacts.
- *Embedders* integrating BEAM management into larger products
  (an APM agent, a release-aware platform, a cloud control plane).

We do not build directly for these audiences; we build for the
tool builders and service developers who do.

**What we are not, and where to look instead:**

- Not an FFI layer. `rustler` is excellent for embedding Rust in
  Erlang/Elixir; we are the inverse direction.
- Not a new BEAM-targeting language. `gleam` exists; we serve
  languages, we do not compete with them.
- Not a VM reimplementation. We read and analyse compiled BEAMs;
  we do not run them.
- Not a complete OTP-application SDK. We cover what tools and
  Rust-side cluster-peer services need to interact *with* the
  BEAM, not what *applications running on the BEAM* need from
  an OTP application framework.
- Not a Rust LSP for Erlang specifically. ELP from WhatsApp is
  that. We may produce LSP servers for our own analysers; we
  are not an LSP framework.
- Not, as a project, a static analyser. The erly toolbox does
  not ship "the erly analyser" as its identity. Analysers
  built *on* erly are first-class applications that may live
  in this workspace, but they are consumers of the toolbox, not
  the toolbox itself. For working static analysers today, see
  `dialyzer` and `eqWAlizer`.

Saying no to the wrong asks is part of the contract. The list
above is the canonical "see X for that" reference.

## Erlang / Elixir / Gleam asymmetry

The three languages we serve have different relationships to the
BEAM, and that asymmetry is reflected in our crates by design.

- **Erlang is the canonical reference.** It is the language the
  BEAM was designed for, the language the runtime documentation
  is written in, and the language whose abstract format `Dbgi`
  emits. When the type lattice, atom semantics, identity types,
  or analysis questions are contested across languages, Erlang
  wins.
- **Elixir compiles to Erlang.** Modules emit standard BEAM
  artefacts with Elixir-specific atoms (`Elixir.Foo`) and
  metadata. Our format and analysis crates handle Elixir BEAMs
  the same as Erlang BEAMs; Elixir-specific source-level
  features (macros, sigils, protocols) get attention only at
  the source-tooling layer.
- **Gleam compiles to Erlang source plus JavaScript.** The BEAM
  artefacts are standard; the source language is genuinely
  different and analysis there has different shape
  (Hindley-Milner rather than success / set-theoretic types).
  Gleam-targeting source tooling is a separate concern from
  Erlang/Elixir source tooling.

What this means in practice:

- Type-system depth is deepest for Erlang, with Elixir
  inheriting Erlang's lattice essentially unchanged, and Gleam
  handled as a subset (HM is a strict subset of set-theoretic
  types).
- Static-analysis breadth tilts toward Erlang. Elixir-specific
  analyses (e.g. macro-hygiene checks) are a separate
  contribution; Gleam-specific analyses (e.g. effect tracking
  through `Result`) are a separate contribution.
- Identity types come from Erlang. Atoms are atoms;
  module-atom encoding differs by language (Elixir prefixes
  with `Elixir.`; Gleam has its own canonical encoding for
  nested modules). The cross-language conversions live in
  `erly-symbols`.

This asymmetry is **by design**, not a deficiency. Asking us to
"treat Gleam as a first-class peer of Erlang in the type
lattice" is asking us to forget the languages' actual
relationship.

## Stage

Pre-1.0. Each crate's individual status (not started / in
progress / ready / shipped, plus the version tag of its first
release) lives in its scope doc. No crate is at 1.0 yet; ADR
0007 specifies what 1.0 commits to and the trigger for cutting
it.

Every release we cut is **complete and fit for production use
within its declared domain.** Version numbers are bookkeeping,
not stages: a crate at v0.1 is not "partial v0.1, more in
v0.2"; it is the first release of a complete-within-its-scope
crate. See `scope-and-completeness.md` for what ready means.

The right design wins; the rename happens. Removing dead
variants is the rule, not the exception. Pre-1.0 is the window
to settle questions about shape, naming, and structure that
will be expensive to revisit once stability obligations begin
-- but pre-1.0 does not loosen the ready bar.

The minimum supported BEAM-side toolchain is pinned in
`mise.toml`. Differential tests, fixture regeneration, and
oracle generation all run against that pin so committed
fixtures are stable between runs.

## Disciplines

Recurring decision rules. Not negotiable on a per-ticket basis.

- **The xtask layer map is authoritative.** Layer rules live in
  `crates/xtask/src/main.rs` `layer_map` and are enforced by
  `cargo xtask check-layers`. Same-layer DAGs are allowed per
  ADR 0009 amending ADR 0001; cargo prevents cycles. Doc
  comments and design docs that disagree are rot, not
  alternative truths.
- **Sans-io for foundation, protocol, and capability codec crates.**
  Distribution, RPC, and trace protocols are state machines that
  take "got bytes" and produce "send bytes." I/O adapter, pool,
  client, node, and host crates are the runtime layer; they may
  use tokio or blocking I/O per ADR 0028. ADR 0002 (narrowed by
  ADR 0028).
- **Salsa is opt-in.** Foundation crates are pure data +
  parsers. Salsa wiring lives in `<base>-salsa` adapter crates.
  ADR 0003.
- **Identity types live in one place.** `erly-symbols` owns
  atoms, module refs, term ids. If yours does not fit, update
  `erly-symbols`. ADR 0004.
- **Per-crate scope doc.** `docs/crates/<name>.md` declares what
  the crate covers, what it does not, what done v0.1 looks
  like, and the performance budget. Required before dependents.
  ADR 0005.
- **Scope distinguishes out-of-domain from deferred (with
  engineering reason).** See `scope-and-completeness.md`. The
  discriminator decides whether a missing piece is principled
  or honest backlog.
- **Real fixtures.** Format and protocol tests use real BEAM
  bytes / real ETF captures / real distribution recordings.
  Synthetic data is for unit-level invariants only. See
  `test-discipline.md`.
- **Differential testing against OTP.** Format and protocol
  crates validate against canonical OTP implementations. ADR
  0008. Property tests against our own model cannot catch
  implementation bias.
- **All crates use the `erly-` prefix.** ADR 0006. Module
  paths inside a crate do not repeat the prefix.
- **No fabrication.** If a fact is uncertain, say so. Verify
  against OTP source, RFCs, or the actual code rather than
  guessing.
