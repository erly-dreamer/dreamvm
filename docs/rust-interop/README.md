# Rust<->BEAM interop -- the v0.8 design home

This directory is the authoritative, self-contained design for DREAM's
v0.8 Rust<->BEAM interop system: the ergonomic layer over the native-call
boundary v0.7 shipped, scoped as a keystone capability -- the thing DREAM
does that neither C BEAM nor plain Rust can tell as a story.

The vision in one line: **the BEAM's magic isn't actors -- it's that
blocking-looking code is free. v0.8 gives that feel to Rust.**

The design law, in one test: **an Elixir `GenServer.call` cannot tell the
target is Rust.** BEAM wire protocols on the wire, compile-time Rust types
on the Rust side, and the abstraction resolved at compile time -- no bridge
objects, no runtime translation layer.

## Reading order

1. `00-vision.md` -- what v0.8 is, who it serves, the story chapters,
   and the explicit non-goals.
2. `01-tiers.md` -- where native code runs: the four process homes and
   the two call-entry shapes.
3. `02-terms-and-codec.md` -- terms across the boundary: `TermRef`,
   `Decode`/`DecodeRef`, the derive layer, containers, bignums, iodata.
4. `03-env-and-suspend.md` -- the typestate `Env`, the five suspend
   verbs, timers, and the borrow law that makes suspension sound.
5. `04-messaging.md` -- mailboxes, `Delivery`, typed requests, replies,
   selective receive (`recv_refs`), and the receive idioms.
6. `05-lifecycle.md` -- spawning, exit reasons, the panic contract,
   supervision from the Elixir tree, and the two-home model.
7. `06-imports.md` -- calling BEAM from Rust: the eval/call/inline
   ladder, `#[beam_module]` typed imports, validation, failure contract.
8. `07-assembly.md` -- how native crates reach the operator's binary:
   the build manifest, `dreamvm build`, trust posture, and the
   `dreamvm-test` facade.
9. `08-observability.md` -- what `process_info`, observer, and the
   `dreamvm:*` introspection surface say about native processes.
10. `09-acceptance.md` -- the one-sentence v0.8 acceptance test and its
    gates.
11. `10-increments.md` -- the ordered buildout: sized increments with
    dependencies and backlog mapping.
12. `11-coming-from-rust.md` / `12-coming-from-erlang.md` -- the
    comparative onboarding docs: each audience's constructs mapped to
    the other side, with the honest tensions broken out (state
    machines, tail recursion, selective receive, hot reload).
13. `13-lints.md` -- machine-checked footguns: the enforcement ladder
    (types > macros > lints) and the DVM-L0xx catalog.
14. `14-embedding.md` -- DREAM as a crate: the inverse deployment
    (`Dream::start`, boot profiles, runtime-ownership modes, the
    adoption ladder).
15. `15-performance.md` -- measured boundary characteristics: the
    two-tax model (language boundary sub-1-OOM; process fabric
    2.5-3.3 OOM, intrinsic), the hop matrix, and the ~1k-iteration
    crossover for Rust-server-vs-OTP-server.
16. `open-questions.md` -- what is deliberately unresolved, each with
    its trigger.
17. `known-issues.md` -- the LIVE register of bugs, parity quirks, API
    papercuts, and accepted-with-reservations design points that lane
    exit-sweeps and integration reviews surface. Part of the
    integration loop: unfixed findings land there, fixed entries are
    deleted. (open-questions = undecided; known-issues = known and
    not yet right.)

## Relationship to the rest of the tree

- `docs/why-dream.md` is the decision-maker-facing statement of the
  whole argument (the two-layer problem, the measured decision rules,
  the honest when-NOT cases) -- the doc to hand a CTO; this directory
  is its engineering substantiation.

- `docs/design/native-boundary-substrate.md` owns the AS-SHIPPED
  substrate description and the substrate delta map (R1-R6, the
  AwaitMailbox implementation spec, the P1-P7 panic-contract status).
  This directory consumes those seams; it does not re-specify them.
- ADR 0025 (Rust-native NIF boundary) is the parent decision; ADRs 0026/
  0027 cover the curated C backends; ADR 0028 the allocator program.
  New ADRs cut by this design are listed in `10-increments.md`.
- `docs/process/backlog.md` owns everything v0.8 that is NOT this new
  feature surface (test-suite work, perf residuals, parity tail). The
  split is deliberate: this directory is the new-capability buildout;
  the backlog is the longer tail worked after it.

## Naming (the rule, stated once)

**Erlang-visible names and the binary are `dreamvm`** (`dreamvm`
binary, `dreamvm build`, `dreamvm:*` BIF modules, `dreamvm_native:*`,
`DreamVM.*` Elixir-side) -- a `dream` hex package already exists,
so the `dream` namespace is not ours to take. **The runtime internals
are DREAM** (Daniel's Rusty Erlang Abstract Machine) -- prose, design
docs, `DREAM_*` env vars. Config FILES keep the shipped `dream.toml`
family (a filename is not an Erlang-visible name). One shipped
exception to migrate: the v0.7-era `dream:*` BIF module
(`dream_mod.rs`) renames to `dreamvm:*` as an early increment --
pre-1.0, no backcompat, zero perf cost.

## Provenance

This design was produced by a full re-derivation pass (2026-07-11):
ground-truth verification against the shipped tree, an adversarial
review of every major commitment, an empirical spike for the fiber
tier's load-bearing claims, and an external prior-art survey (Rustler,
Lunatic, PyO3, wasmtime, ractor, cgo, OTP 28/29). Earlier prototype
material was lifted only where it survived that pass, and re-documented
here in full -- this directory does not reference the prototype archive.
