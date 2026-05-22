# rizer-types-stdlib

- **Tier:** 3 (depends on `rizer-types` + `rizer-symbols`)
- **Phase:** 10 (analysis tier)
- **Status:** building (38-module stdlib + kernel + erlang corpus landed;
  the remaining path to `ready` is `erl_bif_types.erl`-sourced overrides
  for spec-less erlang BIFs and the release-readiness checklist walk --
  see "Coverage status" below)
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

### Type-reference emission (resolved)

A lowered signature does not always reduce to concrete leaves: a spec can
reference a named `-type` (transparent alias) or `-opaque` declaration,
which `rizer-spec-lower` lowers to a *reference node* -- `ctx.user_type(r,
args)` or `ctx.opaque(r, args)` over a `rizer_symbols::TypeRef` -- with the
body registered in the lowering `TypeCtx`'s body table for lazy
resolution. The corpus consumer runs builders against *its own* ctx, which
has no such bodies, so the emitter must reproduce both the reference and
(for transparent aliases) the body. An empirical sweep of the candidate
stdlib surface (~22 modules, ~800 spec clauses) settles the design:

- **Opaque references emit nominally, with no body.** Outside the defining
  module an `-opaque` is nominal (D-OPAQUE-VIEW); its body must *not* be
  consulted. So `Opaque(r, args)` emits `ctx.opaque(<TypeRef>, vec![..])`
  and no `define_*_body` call. This is faithful, not lossy -- and it is
  the entire fix for the `maps` blocker, since `maps:iterator/2` is a local
  opaque. The sweep confirms `rizer-spec-lower` already renders *remote*
  opaque references as `user_type` (opacity is local-only), so the
  emitter's opaque arm only ever fires for a module's own opaques; there
  are zero remote opaque references across the surveyed surface.

- **Transparent references emit a `user_type` node plus a shared body
  registration.** `UserType(r, args)` emits `ctx.user_type(<TypeRef>,
  vec![..])`. To keep the alias from dangling in the consumer's ctx, the
  corpus also ships a generated `register_stdlib_types(ctx)` that
  registers every transparent local `-type` body across the *whole*
  corpus via `ctx.define_body`. Because `TypeRef` is module-qualified and
  the generator lowers all corpus modules into one shared `TypeCtx`, both
  same-module and cross-module-within-the-corpus transparent references
  resolve against the same registry; recursion terminates via the
  lattice's existing expand limits (the same mechanism `lower_spec_db`
  relies on). The consumer calls `register_stdlib_types` once after
  creating its ctx; builders assume the registry is present (the hot path
  does not re-register per lookup).

- **References to types outside the corpus stay nominal (bounded).** A
  transparent reference to a module the corpus does not cover (e.g.
  `qlc:query_handle/0`, `erl_parse:error_info/0`, `sys:system_event/0`)
  has no body to register, so it remains an unresolved `user_type` node --
  nominal to the consumer.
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
universally-quantified type variable, so `rizer-spec-lower` keeps it as a
free `Param` rather than flattening it to `any()`. The corpus therefore
carries the *declared* polymorphism: `map/2` is `(fun((A) -> B), [A]) ->
[B]`, `reverse/1` is `([T]) -> [T]`. This is faithful to the spec (and to
what Dialyzer propagates from the contract), not the lossy all-`any()`
reading. It is **not** inference: preserving *declared* polymorphism is
this layer's job; deriving *undeclared* success typings from a function's
body is the inference layer's. **Consumer contract:** a signature may
contain free `Param`s; the consumer instantiates them at the call site
(`rizer_types::substitute_params`). An uninstantiated `param(N)` is an
opaque placeholder, not a wildcard (`integer()` is not a subtype of a bare
`param(N)`), so a consumer that wants "accepts anything" must instantiate.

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
- `register_stdlib_types(ctx)` registers every transparent local `-type`
  body across the corpus, so a transparent reference inside any covered
  signature resolves rather than dangling; a test asserts a referencing
  signature sees through its alias after registration. Opaque references
  stay nominal by construction.
- Overrides each cite their OTP source.
- Scope doc matches the shipped surface; layer registered at tier 3;
  `just preflight` green.

## Coverage status

The corpus covers a **38-module stdlib + kernel + erlang surface** generated
end to end through the pipeline (`.beam` -> abstract code -> `rizer-spec`
`SpecDb` -> `rizer-spec-lower` lattice types -> emitted builder source):
`application`, `array`, `base64`, `binary`, `calendar`, `code`, `dict`,
`erl_anno`, `erlang`, `ets`, `file`, `filename`, `gb_sets`, `gb_trees`,
`gen_event`, `gen_server`, `gen_statem`, `inet`, `io`, `io_lib`, `lists`,
`logger`, `maps`, `math`, `orddict`, `ordsets`, `os`, `proc_lib`,
`proplists`, `queue`, `rand`, `re`, `sets`, `string`, `supervisor`, `sys`,
`timer`, `unicode` (~1.5k+ signature builders). The `erlang` module is
preloaded (not in any application ebin); its `.beam` is resolved from the
erts ebin via `code:lib_dir(erts)/ebin/erlang.beam`. Its 343
`-spec`-declared BIFs are included. Status stays `building`, not `ready`:
see "Remaining path to ready" below.

What is established:

- The runtime API (`signature(&Mfa) -> Option<SigBuilder>`,
  `build_signature`, `register_stdlib_types`, the local `Signature` /
  `SigClause` types) is stable.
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
  `rizer-spec` accepting the `_` anonymous wildcard type variable, and
  `rizer-erl-ast` folding binary compile-time integer ops in type
  positions (`rand`'s `1 bsl N` range bounds). No module is excluded.

### Remaining path to ready

- **`erl_bif_types.erl`-sourced overrides for spec-less erlang BIFs.**
  `erlang.beam`'s 343 `-spec`-declared BIFs are now in the corpus.
  However, a subset of erlang BIFs carry no `-spec` in `erlang.beam`
  (shadowed by `erl_bif_types.erl` comments, or simply spec-less); these
  resolve to `None` today. The override mechanism (hand-written builders
  that cite their OTP source) covers this gap. Same mechanism applies to
  any other BIF whose `.beam` `-spec` is absent or weaker than what
  `erl_bif_types.erl` declares.
- **Release-readiness checklist walk (ADR 0005).** The `ready` flip is
  held to the full checklist, not a vibe.

A function whose `.beam` carries no `-spec` (and no override) resolves to
`None` -- the corpus never invents a signature.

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
- **Override provenance:** N/A until the `erl_bif_types.erl`-sourced
  overrides land (the path to `ready`); each will carry a citing comment
  and a test / lint asserting overrides do not silently diverge from the
  generated set without a documented reason.

## Open questions

- **Argument-dependent return *refinement* (resolved: out of domain).**
  Some functions (`erlang:element/2`, `lists:keyfind/3`, `lists:nth/2`)
  have return types that depend on argument *values* (e.g.
  `element(2, {a, b}) -> b`). Refining a return from the concrete
  argument types at a call site is the **inference layer's** job, not
  the corpus's: the corpus provides the declared signature (a fact),
  inference instantiates / refines it (a computation). The corpus does
  not model value-dependent refinement. This is distinct from
  `erl_bif_types.erl`-sourced *overrides*, which supply a more precise
  *declared* signature where the `.beam` `-spec` is absent or weaker --
  those are in-domain corpus facts (the path to `ready`).
- **In-scope module set (resolved for v0.1).** The shipped 38-module
  stdlib + kernel + `erlang` surface is the tool-builder-expected day-one
  set; `erl_bif_types.erl`-sourced overrides for spec-less `erlang` BIFs
  are the remaining in-domain addition before `ready`. Elixir / Gleam
  stdlib follow as the multi-language story matures (Deferred, above).
- **`register_stdlib_types` is silently lossy if not called (deferred
  ergonomics).** Transparent aliases (and `erlang`'s `term()` / `string()`)
  resolve only after the consumer calls `register_stdlib_types(ctx)` once;
  forget it and they stay nominal `user_type` tokens -- no error, just
  imprecision. A handle-based API (`StdlibTypes::loaded(ctx) -> Handle`,
  with lookups on the handle) would make the precondition unforgeable.
  Deferred: pre-1.0 shape is cheap, and the right ergonomics want a real
  consumer to anchor them. Revisit when the diarizer adoption wires up.
- **Union/intersection/map member emission is canonically sorted.**
  The emitter sorts union and intersection member strings, and required /
  optional map entry strings, before joining. This makes regeneration diffs
  stable across module-set changes: adding a module no longer reshuffles
  other modules' union/map text (previously observed: adding `erlang`
  reordered some `ets` / `supervisor` unions). Tuple elements, function
  domain args, and cons head/tail are NOT sorted -- those are ordered.
