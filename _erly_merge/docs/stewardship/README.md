# Stewardship

What rizer takes on, what it declines, and the trust model.

## Direction

`rizer` is a composable toolbox of Rust crates for the BEAM and
BEAM-based languages. Each crate is a small, focused unit that:

- Composes cleanly with the others (identity types flow without
  conversion noise; runtime choice is not imposed by foundations).
- Is ready to be reached for in production-like scenarios within
  its declared scope.
- Has a measured performance budget, not aspirations.
- Has been validated against canonical implementations (OTP)
  where applicable.

This is design-first work. Load-bearing decisions land as ADRs in
`../decisions/` before they land in code.

## Audience and identity

`rizer` is the **production-grade Rust toolbox for BEAM tool
builders.** That sentence is the load-bearing identity, and it
shapes who we serve and how we say no.

**Primary audience: tool builders.** People writing static
analyzers, deployment systems, observability agents, language
servers, forensic tools, refactoring engines, custom dashboards,
custom RPC clients. They are first-class users; everything else
follows from serving them well.

**Secondary audiences served via the tools others build:**

- *Operators and SREs* who run BEAM clusters and want better
  introspection, deployment safety, and forensic tools.
- *Language implementers* building new BEAM-targeting languages
  who need to read and write BEAM artefacts.
- *Embedders* integrating BEAM management into larger products
  (an APM agent, a release-aware platform, a cloud control plane).

We do not build directly for these audiences; we build for the
tool builders who do.

**What we are not, and where to look instead:**

- Not an FFI layer. `rustler` is excellent for embedding Rust in
  Erlang/Elixir; we are the inverse direction.
- Not a new BEAM-targeting language. `gleam` exists; we serve
  languages, we do not compete with them.
- Not a VM reimplementation. We read and analyse compiled BEAMs;
  we do not run them.
- Not a complete OTP-application SDK. We cover what *tools* need
  about the BEAM, not what *applications running on the BEAM*
  need.
- Not a Rust LSP for Erlang specifically. `ELP` from WhatsApp is
  that. We may produce LSP servers for our own analysers; we are
  not an LSP framework.
- Not, as a project, a static analyser. The rizer toolbox does
  not ship "the rizer analyser" as its identity. Analysers built
  *on* rizer (such as a future `rizer-checker` once a second
  consumer for the type lattice materialises) are first-class
  applications in the toolbox. For working static analysers
  today, see `dialyzer`, `eqWAlizer`, and `diarizer`.

Saying no to the wrong asks is part of the contract. The list
above is the canonical "see X for that" reference.

## Goals

- **Composable toolbox feel.** Small crates, clean boundaries.
  Types defined once and reused. Foundations do not force a
  framework, runtime, or pattern on consumers.
- **Production-safety per declared scope.** A user can hook a
  crate up to a real workload with reasonable confidence. No
  obvious footguns; no surprising missing functionality.
- **Performant per declared budget.** Each crate declares the
  workload that matters and benchmarks against it. Cold-path
  crates can declare "don't be embarrassing" as their budget.
- **Correct per declared scope.** Round-trip property tests
  for any encode/decode. Differential tests against OTP for
  formats and protocols. Real fixtures, not synthetic.
- **Sans-io foundations.** Protocol logic as state machines.
  Sync, threaded, and async runners are thin adapters at the
  application layer. See ADR 0002.
- **Identity types defined once.** `rizer-symbols` (or its
  successor) is the single home for atoms, module refs, and
  term identities. See ADR 0004.
- **Layered architecture, enforced.** `cargo xtask check-layers`
  rejects upward deps; same-layer DAGs are allowed (cargo
  prevents cycles). See ADR 0001 + ADR 0009.

## Non-goals

These are decisions, not deferrals.

- **Backwards compatibility before 1.0.** Pre-1.0 we delete
  dead variants and rename freely. Post-1.0 stability begins.
- **Crates.io publication before a real second consumer.** A
  crate gets `publish = true` when there is a concrete external
  consumer who isn't us, not before.
- **Universal coverage of the OTP API surface.** Each crate
  declares its scope. Beyond that scope is out of scope.
- **Async runtime adoption in foundation or protocol crates.**
  Sans-io. The application layer picks a runtime. See ADR 0002.
- **DoS-proofness or adversarial-input hardening.** The trust
  model below is the axis we care about. Caps that fail clean
  on corrupt input are in scope; caps tuned to defeat an
  attacker are not.
- **Consuming Dialyzer PLTs as input.** Inherited stance from
  diarizer.
- **Shelling out to Erlang for analysis.** Build-tool shellouts
  for project layout introspection are a separate axis and may
  be accepted in a project-introspection crate.
- **Coverage targets as a metric.** We test what matters; we do
  not chase a number.
- **Refactoring without a forcing function.** Local cleanup in
  code we are actively touching is fine; otherwise we note and
  move on.

## Erlang / Elixir / Gleam asymmetry

The three languages we serve have different relationships to the
BEAM, and that asymmetry is reflected in our crates by design.

- **Erlang is the canonical reference.** It is the language the
  BEAM was designed for, the language the runtime documentation
  is written in, and the language whose abstract format Dbgi
  emits. When the type lattice, atom semantics, identity types,
  or analysis questions are contested across languages, Erlang
  wins.
- **Elixir compiles to Erlang.** Modules emit standard BEAM
  artefacts with Elixir-specific atoms (`Elixir.Foo`) and
  metadata. Our format and analysis crates handle Elixir BEAMs
  the same as Erlang BEAMs; Elixir-specific source-level
  features (macros, sigils, protocols) get attention only at the
  source-tooling layer.
- **Gleam compiles to Erlang source plus JavaScript.** The BEAM
  artefacts are standard; the source language is genuinely
  different and analysis there has different shape (Hindley-Milner
  rather than success / set-theoretic types). Gleam-targeting
  source tooling is a separate concern from Erlang/Elixir source
  tooling.

What this means in practice:

- Type-system depth is deepest for Erlang, with Elixir inheriting
  Erlang's lattice essentially unchanged, and Gleam handled as a
  subset (HM is a strict subset of set-theoretic types).
- Static-analysis breadth tilts toward Erlang. Elixir-specific
  analyses (e.g. macro-hygiene checks) are a separate
  contribution; Gleam-specific analyses (e.g. effect tracking
  through `Result`) are a separate contribution.
- Identity types come from Erlang. Atoms are atoms; module-atom
  encoding differs by language (Elixir prefixes with `Elixir.`;
  Gleam has its own canonical encoding for nested modules). The
  cross-language conversions live in `rizer-symbols`; consult
  diarizer's existing implementation when wiring them.

This asymmetry is **by design**, not a deficiency. Asking us to
"treat Gleam as a first-class peer of Erlang in the type lattice"
is asking us to forget the languages' actual relationship.

## Trust model

Per-crate, with broad shapes:

- **Format crates** (BEAM, ETF, source) trust user-supplied bytes
  from the user's own toolchain. Caps that fail clean on corrupt
  or wrong-version input are in scope; hardening against adversaries
  is not.
- **Protocol crates** (distribution, EPMD, RPC) trust authenticated
  peers (cookie-based) for the protocol's claims about identity and
  framing. They do not trust message contents to be well-formed --
  decoding errors are surfaced, not assumed away.
- **Analysis crates** trust their inputs (IR produced by upstream
  crates). Validation is at the format-crate boundary.
- **Application crates** make their own trust decisions per the
  deployment shape.
- Same-access caveat applies (user attacking themselves is out of
  scope).

## Resilience

Things-go-wrong axis, not adversary axis.

- Format errors are values, not panics.
- Protocol decode errors surface as typed errors; the caller
  decides whether to disconnect, log, or recover.
- `panic!` is reserved for invariant violations -- "this state
  cannot exist by construction" -- not for user-facing input
  errors.
- Foundation crates do not log; they return data. Application
  crates log.

## Performance

Performance is per-crate budget, declared in `../crates/<name>.md`.

- Hot paths get measured; benchmarks run in CI.
- Regressions block merges on a crate's hot path. They do not
  block merges on cold paths.
- "Make it fast later" usually means "rewrite it later." Design
  for the budget up front.
- "Realistic N" matters: a microbenchmark on a 5-element input
  is not signal for a workload that runs on 5000.

## Test discipline

- Real BEAM bytes / real ETF captures / real distribution
  recordings, committed as fixtures. A test harness that
  generates them lives in the workspace.
- Property tests for any round-trip operation.
- Differential tests against OTP for formats and protocols
  where applicable: encode in Rust, decode with `binary_to_term/1`
  in a subprocess; read a BEAM with our parser and `beam_lib`.
- Fuzzing for any parser, with a corpus seeded from real
  fixtures.
- Slow tests = slow code; fix the code, do not hide the test.
- Failing test before fix wherever possible.

## Ecosystem citizenship

We are guests in the BEAM ecosystem. Being a good citizen is part
of what production-grade means.

- **File OTP issues upstream when we find them.** Differential
  testing against `binary_to_term/1`, `beam_lib:chunks/2`, real
  EPMD, and real distribution sessions sometimes surfaces OTP doc
  ambiguities or behaviours the docs do not cover. When that
  happens, we report it. Our differential tests are not just
  internal validation; they are a quiet correctness oracle for
  the wider ecosystem.
- **Cite OTP source as authority.** When an ADR or a scope doc
  hinges on a behaviour, the local OTP source
  (`~/github/erlang/otp/`) and the published OTP docs are the
  reference. We do not rely on memory or training data for
  protocol shapes, chunk layouts, or ETF tag tables.
- **Stay compatible with what tools expect.** When our outputs
  are consumable by other tools (e.g. emitting LSP types,
  producing release tarballs that release_handler can apply,
  shaping diagnostics for CI integrations), we follow the
  canonical format rather than inventing parallel ones.
- **Be honest about scope.** The "see X for that" list in the
  identity section is what good citizenship looks like in writing:
  pointing users at the right tool for their actual need, even
  when that tool is not us.
- **No silent OTP-version drift.** When an OTP release changes
  the format or protocol we depend on (a new `Dbgi` backend tag,
  a new dist capability flag, a renumbered ETF tag), we acknowledge
  it in the affected crate's scope doc and bump the supported
  range deliberately. We do not silently follow the latest.

This is the long-game part of correctness: the ecosystem is
older than us and will outlast us; behaving well within it is
how we earn the trust the toolbox claim depends on.

## Common shapes -> outcomes

- "Add async to this protocol crate" -> decline; sans-io. ADR 0002.
- "Add salsa to this foundation crate" -> decline; adapter crate.
  ADR 0003.
- "Define a new atom type because mine has different metadata" ->
  decline; update `rizer-symbols`. ADR 0004.
- "Ship a crate without a scope doc" -> decline. ADR 0005.
- "Match Dialyzer behaviour byte-for-byte" -> decline; not a goal.
- "Skip differential testing because property tests cover it" ->
  usually no for format / protocol crates. Property tests against
  our own implementation cannot catch implementation bias.
- "Drop the prefix because the crate name is verbose" -> decline.
  ADR 0006.
- "Write the cool app before the foundation it sits on is solid"
  -> decline. Foundations first.
