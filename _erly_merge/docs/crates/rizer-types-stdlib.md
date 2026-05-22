# rizer-types-stdlib

- **Tier:** 3 (depends on `rizer-types` + `rizer-symbols`)
- **Phase:** 10 (analysis tier)
- **Status:** building (vertical-slice pilot over `lists`;
  the full module set is the fan-out step -- see "Pilot status" below)
- **Depends on:** `rizer-types` (tier 2, the lattice + `TypeCtx`),
  `rizer-symbols` (tier 1, `Mfa` / `Atom` / `ModuleRef`).

## What this crate is

The OTP / Elixir / Gleam standard-library type signature corpus over the
`rizer-types` lattice. For a tool builder, this is "what does
`lists:map/2` return given its arguments" -- the built-in knowledge a
type-aware analysis needs that does not come from the user's own source.
It is the OTP-faithful half of the type story: `rizer-types` is the pure
algebra; this crate is the data that pins the algebra to the real BEAM
standard library.

It is split out from `rizer-types` (ADR 0027) so the algebra crate stays
lean and the heavy generated data -- with its own size, OTP-version-drift
lifecycle, and no-fabrication discipline -- has a focused home. (Diarizer
keeps the analogous `builtins` inside its types crate; rizer separates
them because the corpus is large generated data with a version lifecycle
distinct from the algebra.)

## Scope

- A lookup surface: given an `Mfa` (and optionally the lattice types of
  the actual arguments), return the function's signature as
  `rizer-types` `Type`s, constructed into a caller-supplied `TypeCtx`.
- Coverage of the standard library a tool builder expects: `erlang`,
  `lists`, `maps`, `sets`, `string`, `binary`, `io` / `io_lib`, `ets`,
  `file`, `inet`, `code`, `gen_server` / `gen_statem` callbacks, and the
  rest of the kernel / stdlib surface. Elixir `Kernel` / `Enum` / `Map`
  / etc. and Gleam stdlib as the multi-language story matures.
- Built-in *type aliases* (e.g. `string()`, `iodata()`, `timeout()`)
  resolved into lattice types.

### Corpus representation (resolved)

A signature is a set of `rizer-types` `Type`s, which are **arena indices
into a `TypeCtx`** -- not serializable constants, and only meaningful
against the ctx that minted them. So the corpus cannot store `Type`
values directly. The resolved design: the corpus stores **generated
builder functions**. The `gen-types-stdlib` generator lowers each OTP
spec to a `Type` (via `rizer-spec-lower`), then walks that `Type`
recursively through `TypeCtx::kind` and emits the equivalent `TypeCtx`
constructor calls as Rust source -- one `fn build(ctx: &TypeCtx) ->
LoweredSpec` per `(module, name, arity)`. At runtime, `signature(mfa)`
returns the matching builder, which the caller runs against its own
`TypeCtx`.

This keeps `rizer-types` untouched and the corpus self-contained (the
generator owns the `Type -> Rust source` emitter; the corpus depends only
on `rizer-types` + `rizer-symbols`). A serializable `TypeDescr` projection
of a lattice type (the deferred item in `rizer-types`'s scope doc) is
*deliberately not* introduced here: emitting builder code needs no such
projection, and `TypeDescr`'s only other prospective consumer (a
primed-signature cache) is speculative. Add it when that consumer is real
(per `rizer-types.md`'s deferral), not for the stdlib corpus.

### Generation (no fabrication)

The corpus is **generated, never transcribed from memory**. A new
`cargo xtask gen-types-stdlib` target reads the `mise.toml`-pinned OTP /
Elixir / Gleam installs -- the `-spec` / `Dbgi` type info in the shipped
`.beam` files and the documented type aliases -- and emits committed Rust
source under `src/generated/`. This is the same discipline as the
oracle / fixture generators: the pinned toolchain is the reference, and
regeneration is a deliberate, reviewed step. Hand-written *overrides* are
allowed for signatures the automated extraction cannot express precisely
(diarizer carries `erlang_overrides` / `stdlib_overrides` for exactly
this), but each override cites its OTP source and says why the generated
form was insufficient.

## Out of scope

### Out of domain

- **The lattice algebra.** `rizer-types` owns construction and the
  operations. This crate only *builds* types using that API.
- **Inference over user code.** Deriving signatures for the user's own
  functions is the inference crate's job. This crate covers the
  standard library only.
- **Spec parsing of user source.** Lifting a user module's `-spec` is
  the IR-lift layer's job.

### Deferred (with engineering reason)

- **Full Elixir / Gleam stdlib parity with the Erlang surface.** The
  Erlang/OTP surface lands first (it is the canonical reference per
  CLAUDE.md, and Elixir compiles through it). Elixir and Gleam stdlib
  coverage follows as the multi-language analysis story is exercised.
  Asymmetric depth is by design, not a gap (per CLAUDE.md). Trigger:
  Elixir / Gleam analysis consumers in active work.
- **Multi-OTP-version corpora.** v0.1 generates against the single
  `mise.toml`-pinned OTP major. Version-tagged corpora ride the
  multi-OTP fixture infrastructure (`docs/stewardship/multi-otp-fixtures.md`)
  when it is promoted.

## Definition of done for v0.1

- `cargo xtask gen-types-stdlib` exists and regenerates the corpus
  against the pinned toolchain reproducibly.
- The lookup surface resolves the in-scope module set's exported
  functions to lattice signatures, verified against the generating BEAM
  metadata (not assumed).
- Overrides each cite their OTP source.
- Scope doc matches the shipped surface; layer registered at tier 3;
  `just preflight` green.

## Pilot status

The crate currently ships a **vertical-slice pilot** that proves the
full generation pipeline (`.beam` -> abstract code -> `rizer-spec`
`SpecDb` -> `rizer-spec-lower` lattice types -> emitted builder source)
on a small module set: **`lists`**. Status stays `building`, not
`ready` -- a single-module corpus is not "complete and fit for
production use within its declared domain."

What the pilot establishes and what remains:

- The runtime API (`signature(&Mfa) -> Option<SigBuilder>`,
  `build_signature`, the local `Signature` / `SigClause` types) is in
  place and stable in shape.
- `cargo xtask gen-types-stdlib` runs the whole pipeline against the
  `mise.toml`-pinned OTP and emits committed builder source under
  `src/generated/`. Adding a module to the pilot's module list and
  rerunning is the fan-out mechanism.
- **Emitter type-reference support (fan-out prerequisite).** The
  `Type -> Rust source` emitter currently fails loud on `Opaque` /
  `UserType` references. Fan-out past `lists` needs the emitter to
  (a) emit opaque references as nominal `ctx.opaque(TypeRef, args)`
  (the body is not needed by external consumers -- opaques are nominal
  outside their defining module), and (b) handle transparent user-type
  aliases faithfully -- either resolve/inline them at generation time,
  or emit `define_body` registrations -- so a referenced alias is not
  left dangling. `maps` was deferred from the pilot precisely because
  `maps:filter/2` references the opaque `maps:iterator/2`.
- **Fan-out (next step):** extend the generator's module list to the
  full in-scope stdlib / kernel surface (`erlang`, `maps`, `sets`,
  `string`, `binary`, `io` / `io_lib`, `ets`, `file`, `inet`, `code`,
  the `gen_*` callbacks, ...). The exact "complete" set is finalised
  against the generated surface per the Open Question below.
- **Hand-written argument-dependent overrides** (`erlang:element/2`,
  `lists:keyfind/3`, `lists:nth/2` element-typing, ...) are **not** in
  the pilot. The pilot proves the spec-derived path only; overrides are
  a fan-out concern (and the subject of the "Argument-dependent
  signatures" Open Question). A function whose `.beam` carries no
  `-spec` resolves to `None` -- the corpus never invents a signature.

## Differential / correctness posture (ADR 0008)

Unlike the algebra crate, this crate *does* carry an OTP-faithful
obligation: the signatures must match what OTP actually declares. The
generator reads the pinned OTP's own type info, so the corpus is
generated *from* the reference rather than differential-tested against
it -- the generation step is the fidelity guarantee, and a round-trip
check (regenerate, diff against committed) is the regression gate.
Hand-written overrides are the one place fabrication could creep in;
they are reviewed against cited OTP source.

## Trust model / performance / runtime stance

Pure data + lookup; sans-io, no async, no salsa, no logging. Lookups are
a map keyed on `Mfa`; signature construction is a handful of `TypeCtx`
calls. Cold path relative to the inference inner loop (a signature is
built once and cached by the consumer). "Don't be embarrassing" budget;
no benchmark gate at v0.1.

## Test strategy

- **Generation round-trip (regression gate):** `cargo xtask
  check-types-stdlib` re-renders every covered module from the pinned
  OTP and byte-compares against the committed `src/generated/<module>.rs`
  (the generator is deterministic and rustfmt-normalised). It points at
  `cargo xtask gen-types-stdlib` when they drift -- the corpus's
  equivalent of `check-companion-beams`. Regenerate with
  `cargo xtask gen-types-stdlib`.
- **Lookup tests** (`tests/lookup.rs`): a sample of well-known
  signatures resolve and build into the expected lattice shapes,
  asserted by subtyping against shapes verified from the OTP source
  (`lib/stdlib/src/lists.erl`):
  - monomorphic returns checked directly -- `lists:all/2 ->
    boolean()`, `lists:flatlength/1 -> non_neg_integer()`,
    `lists:concat/1 -> string()`;
  - polymorphic specs (a `when`-constrained variable lowers to a
    `ParamId` residue, not the substituted body) checked via
    `substitute_params` -- e.g. `lists:reverse/1`'s arg becomes
    `[integer()]` after substituting the param;
  - resolution edges -- out-of-coverage module, unknown name, wrong
    arity all return `None`.
- **Override provenance:** N/A for the pilot (no overrides yet); when
  fan-out adds them, every override carries a citing comment and a test
  / lint asserts overrides are not silently diverging from the generated
  set without a documented reason.

## Open questions

- **Argument-dependent signatures.** Some functions (`erlang:element/2`,
  `lists:keyfind/3`) have return types that depend on argument types /
  values. Decide how much argument-sensitivity the lookup surface
  models vs returns a widened result. Diarizer's `erlang_overrides`
  shows the precedent for the high-value cases.
- **Exact in-scope module set for v0.1 "complete."** Run the
  tool-builder test: which modules would a third-party BEAM type tool
  expect on day one. Finalize when building, against the generated
  surface rather than a guessed list.
