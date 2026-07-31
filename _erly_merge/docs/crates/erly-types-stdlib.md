# erly-types-stdlib

- **Tier:** 3 (depends on `erly-types` + `erly-symbols`)
- **Phase:** 10 (analysis tier)
- **Status:** ready (v0.1) -- 38-module stdlib + kernel + `erlang` corpus,
  ~1.8k signature builders (1821 against the OTP 29 pin); completeness
  is gate-enforced
  (`check-types-stdlib-coverage`) and drift-gated (`check-types-stdlib`),
  both in `just preflight`. See "Coverage status" below.
- **Depends on:** `erly-types` (tier 2, the lattice + `TypeCtx`),
  `erly-symbols` (tier 1, `Mfa` / `Atom` / `ModuleRef`).

## What this crate is

The OTP / Elixir / Gleam standard-library type signature corpus over the
`erly-types` lattice. For a tool builder, this is "what does
`lists:map/2` return given its arguments" -- the built-in knowledge a
type-aware analysis needs that does not come from the user's own source.
It is the OTP-faithful half of the type story: `erly-types` is the pure
algebra; this crate is the data that pins the algebra to the real BEAM
standard library.

It is split out from `erly-types` (ADR 0027) so the algebra crate stays
lean and the heavy generated data -- with its own size, OTP-version-drift
lifecycle, and no-fabrication discipline -- has a focused home. (Prior-art
analysers keep the analogous `builtins` inside their types crate; erly
separates them because the corpus is large generated data with a version
lifecycle distinct from the algebra.)

## Scope

- A lookup surface: given an `Mfa` (and optionally the lattice types of
  the actual arguments), return the function's signature as
  `erly-types` `Type`s, constructed into a caller-supplied `TypeCtx`.
- Coverage of the standard library a tool builder expects: `erlang`,
  `lists`, `maps`, `sets`, `string`, `binary`, `io` / `io_lib`, `ets`,
  `file`, `inet`, `code`, `gen_server` / `gen_statem` callbacks, and the
  rest of the kernel / stdlib surface. Elixir `Kernel` / `Enum` / `Map`
  / etc. and Gleam stdlib as the multi-language story matures.
- Built-in *type aliases* (e.g. `string()`, `iodata()`, `timeout()`)
  resolved into lattice types.

### Corpus representation (resolved)

A signature is a set of `erly-types` `Type`s, which are **arena indices
into a `TypeCtx`** -- not serializable constants, and only meaningful
against the ctx that minted them. So the corpus cannot store `Type`
values directly. The resolved design: the corpus stores **generated
builder functions**. The `gen-types-stdlib` generator lowers each OTP
spec to a `Type` (via `erly-spec-lower`), then walks that `Type`
recursively through `TypeCtx::kind` and emits the equivalent `TypeCtx`
constructor calls as Rust source -- one `fn build(ctx: &TypeCtx) ->
LoweredSpec` per `(module, name, arity)`. At runtime, `signature(mfa)`
returns the matching builder, which the caller runs against its own
`TypeCtx`.

This keeps `erly-types` untouched and the corpus self-contained (the
generator owns the `Type -> Rust source` emitter; the corpus depends only
on `erly-types` + `erly-symbols`). A serializable `TypeDescr` projection
of a lattice type (the deferred item in `erly-types`'s scope doc) is
*deliberately not* introduced here: emitting builder code needs no such
projection, and `TypeDescr`'s only other prospective caller (a
primed-signature cache) is speculative. Add it when that caller is real
(per `erly-types.md`'s deferral), not for the stdlib corpus.

### Type-reference emission (resolved)

A lowered signature does not always reduce to concrete leaves: a spec can
reference a named `-type` (transparent alias) or `-opaque` declaration,
which `erly-spec-lower` lowers to a *reference node* -- `ctx.user_type(r,
args)` or `ctx.opaque(r, args)` over a `erly_symbols::TypeRef` -- with the
body registered in the lowering `TypeCtx`'s body table for lazy
resolution. The corpus caller runs builders against *its own* ctx, which
has no such bodies, so the emitter must reproduce both the reference and
(for transparent aliases) the body. An empirical sweep of the candidate
stdlib surface (~22 modules, ~800 spec clauses) settles the design:

- **Opaque references emit nominally, with no body.** Outside the defining
  module an `-opaque` is nominal (D-OPAQUE-VIEW); its body must *not* be
  consulted. So `Opaque(r, args)` emits `ctx.opaque(<TypeRef>, vec![..])`
  and no `define_*_body` call. This is faithful, not lossy -- and it is
  the entire fix for the `maps` blocker, since `maps:iterator/2` is a local
  opaque. The sweep confirms `erly-spec-lower` already renders *remote*
  opaque references as `user_type` (opacity is local-only), so the
  emitter's opaque arm only ever fires for a module's own opaques; there
  are zero remote opaque references across the surveyed surface.

- **Transparent references emit a `user_type` node plus a shared body
  registration.** `UserType(r, args)` emits `ctx.user_type(<TypeRef>,
  vec![..])`. To keep the alias from dangling in the caller's ctx, the
  corpus also ships a generated `register_stdlib_types(ctx)` that
  registers every transparent local `-type` body across the *whole*
  corpus via `ctx.define_body`. Because `TypeRef` is module-qualified and
  the generator lowers all corpus modules into one shared `TypeCtx`, both
  same-module and cross-module-within-the-corpus transparent references
  resolve against the same registry; recursion terminates via the
  lattice's existing expand limits (the same mechanism `lower_spec_db`
  relies on). The caller calls `register_stdlib_types` once after
  creating its ctx; builders assume the registry is present (the hot path
  does not re-register per lookup).

- **References to types outside the corpus stay nominal (bounded).** A
  transparent reference to a module the corpus does not cover (e.g.
  `qlc:query_handle/0`, `erl_parse:error_info/0`, `sys:system_event/0`)
  has no body to register, so it remains an unresolved `user_type` node --
  nominal to the caller.
  This is the declared module-set boundary, not a costume: covering it
  means pulling those modules into the corpus, which is the fan-out lever
  itself. The bound shrinks as the corpus grows.

The shared-ctx generation means `gen-types-stdlib` lowers the full module
set in one pass and emits per-module signature files plus one shared
`generated/types.rs` (the body registry); `check-types-stdlib` re-renders
the whole set and diffs each file.

### Parametric polymorphism (resolved)

OTP's higher-order specs declare type variables (`lists:map(Fun, List1) ->
List2 when Fun :: fun((A) -> B), List1 :: [A], List2 :: [B], A :: term(),
B :: term()`). A var bound to the top type (`A :: term()`) is a genuine
universally-quantified type variable, so `erly-spec-lower` keeps it as a
free `Param` rather than flattening it to `any()`. The corpus therefore
carries the *declared* polymorphism: `map/2` is `(fun((A) -> B), [A]) ->
[B]`, `reverse/1` is `([T]) -> [T]`. This is faithful to the spec (and to
what Dialyzer propagates from the contract), not the lossy all-`any()`
reading. It is **not** inference: preserving *declared* polymorphism is
this layer's job; deriving *undeclared* success typings from a function's
body is the inference layer's. **Caller contract:** a signature may
contain free `Param`s; the caller instantiates them at the call site
(`erly_types::substitute_params`). An uninstantiated `param(N)` is an
opaque placeholder, not a wildcard (`integer()` is not a subtype of a bare
`param(N)`), so a caller that wants "accepts anything" must instantiate.

### Re-exports

```text
pub use erly_symbols::Mfa;
pub use erly_types::{Type, TypeCtx, WideningParams};
```

`signature` is keyed by `Mfa`, `SigClause::args` / `ret` are `Type`s,
and `fresh_ctx` / `fresh_ctx_with_widening` hand back a `TypeCtx` built
with `WideningParams`. Nameable from this crate's root so a caller
reading a signature needs no direct dependency on the defining crates.

### Performance helpers: `fresh_ctx` / `fresh_ctx_with_widening`

`register_stdlib_types` costs ~2ms on a cold call (it registers every
transparent `-type` body across the full corpus). Callers that spin up
many short-lived `TypeCtx` instances -- e.g. per-SCC or per-module in an
inference run -- would pay that cost on every context. Two exported helpers
amortise it via a per-thread cached template ctx:

```text
/// Return a new TypeCtx pre-populated with the stdlib type bodies
/// (registered via register_stdlib_types). The context is forked from
/// a per-thread cached template so the ~2ms registration cost is paid
/// at most once per thread.
pub fn fresh_ctx() -> TypeCtx;

/// Same as fresh_ctx but forks with the supplied widening parameters
/// instead of the template's default.
pub fn fresh_ctx_with_widening(widening: WideningParams) -> TypeCtx;
```

These are convenience wrappers over `TypeCtx::fork()` / `TypeCtx::fork_with_widening()`;
the per-thread template is initialised lazily on first call and reused
for all subsequent `fresh_ctx` calls on the same thread. Forks share the
template's immutable arena and table snapshots while keeping independent
local overlays, so repeated calls do not clone the generated corpus state.

### Generation (no fabrication)

The corpus is **generated, never transcribed from memory**. A new
`cargo xtask gen-types-stdlib` target reads the `mise.toml`-pinned OTP /
Elixir / Gleam installs -- the `-spec` / `Dbgi` type info in the shipped
`.beam` files and the documented type aliases -- and emits committed Rust
source under `src/generated/`. This is the same discipline as the
oracle / fixture generators: the pinned toolchain is the reference, and
regeneration is a deliberate, reviewed step. The corpus carries **no
hand-written overrides** -- every documented function in the module set
already declares a `.beam` `-spec`, so extraction is complete (see
"Coverage status"). A hand-written override with cited OTP provenance is
the escape hatch should automated extraction ever prove insufficient for a
documented function; none is needed today.

## Out of scope

### Out of domain

- **The lattice algebra.** `erly-types` owns construction and the
  operations. This crate only *builds* types using that API.
- **Inference over user code.** Deriving signatures for the user's own
  functions is the inference crate's job. This crate covers the
  standard library only.
- **Spec parsing of user source.** Lifting a user module's `-spec` is
  the IR-lift layer's job.
- **Signatures for spec-less exported functions.** Across the corpus
  module set, 114 exported functions carry no `.beam` `-spec`. An empirical
  sweep (the `check-types-stdlib-coverage` discriminator) classifies all of
  them: 108 are undocumented internals (`-doc false` -- e.g.
  `inet:getaddr_tm/3`, `gen_server:init_it/6`, `io_lib:collect_chars/4`)
  and 6 are the compiler-injected `behaviour_info/1`. **Zero** are
  documented. Undocumented internals have no authoritative type source: not
  in their `.beam`, not in `erl_bif_types.erl` (which declares only
  value-dependent *refinements* for spec-*carrying* BIFs -- itself
  out-of-domain, the inference layer's job), and inventing one would be
  fabrication. A tool builder analyzing user code does not encounter calls
  to VM-internal plumbing. `behaviour_info/1` is served by `erly-behaviours`
  (behaviour introspection), not modeled per-module here. These resolve to
  `None` -- correct, not a gap: the corpus never invents a signature. (The
  earlier "path to ready" framing -- `erl_bif_types.erl`-sourced overrides
  for spec-less `erlang` BIFs -- rested on a false premise: the 5 spec-less
  `erlang` exports are all `-doc false` internals absent from
  `erl_bif_types.erl`.)

### Deferred (with engineering reason)

- **Full Elixir / Gleam stdlib parity with the Erlang surface.** The
  Erlang/OTP surface lands first (it is the canonical reference per
  AGENTS.md, and Elixir compiles through it). Elixir and Gleam stdlib
  coverage follows as the multi-language analysis story matures.
  Asymmetric depth is by design, not a gap (per AGENTS.md). Trigger:
  the multi-language analysis substrate exercising Elixir / Gleam
  signatures in real analysis paths.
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
- `register_stdlib_types(ctx)` registers every transparent local `-type`
  body across the corpus, so a transparent reference inside any covered
  signature resolves rather than dangling; `tests/resolution.rs` asserts
  that a referencing signature sees through its alias after registration
  and that an opaque reference stays nominal outside its defining module
  per D-OPAQUE-VIEW.
- Completeness is gate-enforced: `cargo xtask check-types-stdlib-coverage`
  asserts every *documented* function in the module set carries a `-spec`
  (so it has a builder). No overrides exist (none needed -- extraction is
  complete); the override-provenance discipline applies if one is ever
  added.
- Scope doc matches the shipped surface; layer registered at tier 3;
  `just preflight` green (now including `check-types-stdlib` and
  `check-types-stdlib-coverage`).

## Coverage status

The corpus covers a **38-module stdlib + kernel + erlang surface** generated
end to end through the pipeline (`.beam` -> abstract code -> `erly-spec`
`SpecDb` -> `erly-spec-lower` lattice types -> emitted builder source):
`application`, `array`, `base64`, `binary`, `calendar`, `code`, `dict`,
`erl_anno`, `erlang`, `ets`, `file`, `filename`, `gb_sets`, `gb_trees`,
`gen_event`, `gen_server`, `gen_statem`, `inet`, `io`, `io_lib`, `lists`,
`logger`, `maps`, `math`, `orddict`, `ordsets`, `os`, `proc_lib`,
`proplists`, `queue`, `rand`, `re`, `sets`, `string`, `supervisor`, `sys`,
`timer`, `unicode` (1821 signature builders against the OTP 29 pin).
The `erlang` module is preloaded (not in any application ebin); its
`.beam` is resolved from the erts ebin via
`code:lib_dir(erts)/ebin/erlang.beam`. Its 346 `-spec`-declared BIFs
are included. The corpus is **complete within its
declared domain** (the documented stdlib/kernel/erlang surface) and
gate-enforced as such: see "Completeness" below.

What is established:

- The runtime API (`signature(&Mfa) -> Option<SigBuilder>`,
  `build_signature`, `register_stdlib_types`, `fresh_ctx`,
  `fresh_ctx_with_widening`, the local `Signature` / `SigClause` types)
  is stable.
- `cargo xtask gen-types-stdlib` lowers the whole `MODULES` set into one
  shared `TypeCtx`, resolves each module's `.beam` via `code:which/1`
  (reaching stdlib *and* kernel uniformly), and emits the committed
  `src/generated/` tree (per-module files + `types.rs` registry +
  `mod.rs` dispatch). Adding a module to `MODULES` and rerunning is the
  fan-out mechanism; `check-types-stdlib` is the determinism gate.
- Type references resolve per "Type-reference emission" above: opaque
  refs nominal, transparent refs via `register_stdlib_types`. `sys` and
  `proc_lib` are now in-corpus (their transparent bodies registered in
  `types.rs`); out-of-corpus refs remain nominal at the declared boundary.
  The `erlang` module's transparent type aliases (e.g. `term/0`,
  `boolean/0`, `string/0`) are now included in the corpus body registry.
- Two lower-tier fixes that the fan-out depended on landed first:
  `erly-spec` accepting the `_` anonymous wildcard type variable, and
  `erly-erl-ast` folding binary compile-time integer ops in type
  positions (`rand`'s `1 bsl N` range bounds). No module is excluded.

### Completeness

The "complete within the declared domain" claim is **executable**, not a
vibe. `cargo xtask check-types-stdlib-coverage` runs
`oracles/types-stdlib/coverage_probe.erl` against the pinned OTP, feeding it
the corpus module set on stdin, and asserts that **every documented
function carries a `.beam` `-spec`** (and hence a generated builder). The
discriminator is authoritative: `module_info(exports)` for the surface, the
`-spec` attributes in the `.beam` abstract code for the spec'd set, and the
EEP-48 `code:get_doc/1` doc chunk for documentation status.

The empirical result on the pinned OTP is that every documented function in
the module set carries a `.beam` `-spec`; spec-less exports are either
`-doc false` internals or the compiler-injected `behaviour_info/1` (both
out-of-domain; see Out of scope). A function whose `.beam` carries no
`-spec` resolves to `None` -- the corpus never invents a signature, and the
gate proves nothing documented falls into that bucket.

This gate is also the **no-silent-drift guard**: bumping the pinned OTP to a
release that newly documents a spec-less function (or adds one) trips the
check in `just preflight`, forcing a deliberate coverage decision rather
than a silent gap.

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
built once and cached by the caller). "Don't be embarrassing" budget;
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
  signatures across modules resolve and build into the expected lattice
  shapes, asserted by subtyping against shapes verified from the OTP
  source:
  - monomorphic returns checked directly -- `string:length/1 ->
    non_neg_integer()`, `binary:part/2 -> binary()`,
    `calendar:day_of_the_week/3 -> 1..7`;
  - `when`-constrained variables lower with the bound *substituted in*,
    except a var bound to the top type (`T :: term()`) which stays a
    polymorphic `Param` -- so `lists:reverse/1` is `([T]) -> [T]` (arg and
    return share the element param) and `lists:map/2` is
    `(fun((A) -> B), [A]) -> [B]`; the test instantiates `T := integer()`
    and asserts both sides become `[integer()]`. A monomorphic return is
    also checked to not have silently widened to `any()`;
  - cross-module transparent resolution -- after
    `register_stdlib_types`, `file:change_time/2`'s `date_time` arg sees
    through to `calendar:datetime/0`;
  - resolution edges -- out-of-coverage module, unknown name, wrong
    arity all return `None`.
- **Type-reference resolution tests** (`tests/resolution.rs`,
  5 tests): transparent alias resolution through
  `maps:iterator_order(Key)` body (verified against
  `lib/stdlib/src/maps.erl`); opaque nominal isolation for
  `maps:iterator(Key, Value)` outside the defining module per
  D-OPAQUE-VIEW. These are distinct from `tests/lookup.rs` in
  that they verify the *resolution* contract, not just that
  signatures are registered and buildable.
- **Inline unit tests** (`src/template.rs`, 3 tests): `fresh_ctx()`
  resolves stdlib aliases; two forks of `fresh_ctx()` are
  independent (body tables diverge after fork);
  `fresh_ctx_with_widening` overrides widening params correctly.
- **Completeness gate** (`cargo xtask check-types-stdlib-coverage`,
  wired into `just preflight`): asserts the corpus covers every documented
  function in the module set (no documented `-spec`-less export). This is
  the executable form of the "complete within declared domain" claim and a
  no-silent-drift guard on OTP bumps. The discriminator's failure path was
  verified during development against a throwaway module (a documented
  spec-less export is flagged; `-doc false` internals and `behaviour_info/1`
  are not), matching this repo's convention that oracle probes are trusted
  tooling validated by real runs rather than xtask unit tests.
- **Override provenance:** no overrides exist (extraction is complete --
  every documented function carries a `.beam` `-spec`). If one is ever
  added, it carries a citing comment and the coverage gate is the backstop
  against silent divergence from the generated set.

## Open questions

- **Argument-dependent return *refinement* (resolved: out of domain).**
  Some functions (`erlang:element/2`, `lists:keyfind/3`, `lists:nth/2`)
  have return types that depend on argument *values* (e.g.
  `element(2, {a, b}) -> b`). Refining a return from the concrete
  argument types at a call site is the **inference layer's** job, not
  the corpus's: the corpus provides the declared signature (a fact),
  inference instantiates / refines it (a computation). The corpus does
  not model value-dependent refinement. (`erl_bif_types.erl` is precisely
  this value-dependent refinement table for spec-carrying BIFs; with top
  arguments it returns the declared `-spec`, so it adds nothing to the
  corpus's *declared* facts and everything to the inference layer's
  *computed* ones.)
- **In-scope module set (resolved for v0.1).** The shipped 38-module
  stdlib + kernel + `erlang` surface is the tool-builder-expected day-one
  set, and an empirical sweep confirmed it is complete for documented
  functions (see Completeness). Elixir / Gleam stdlib follow as the
  multi-language story matures (Deferred, above).
- **`register_stdlib_types` is silently lossy if not called (speculative
  ergonomics).** Transparent aliases (and `erlang`'s `term()` / `string()`)
  resolve only after the caller calls `register_stdlib_types(ctx)` once;
  forget it and they stay nominal `user_type` tokens -- no error, just
  imprecision. A handle-based API (`StdlibTypes::loaded(ctx) -> Handle`,
  with lookups on the handle) would make the precondition unforgeable.
  *Speculative ergonomics:* the current shape is correct (calling
  `register_stdlib_types` is documented in the crate docs and quick
  start); the handle-based shape is sugar that earns its place when a
  caller anchors the ergonomics.
- **Union/intersection/map member emission is canonically sorted.**
  The emitter sorts union and intersection member strings, and required /
  optional map entry strings, before joining. This makes regeneration diffs
  stable across module-set changes: adding a module no longer reshuffles
  other modules' union/map text (previously observed: adding `erlang`
  reordered some `ets` / `supervisor` unions). Tuple elements, function
  domain args, and cons head/tail are NOT sorted -- those are ordered.
