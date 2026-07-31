# erly-behaviours

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-symbols`, `erly-erl-ast`, `erly-etf`)

## What this crate is

A typed view over OTP behaviour declarations and their callback
surface, with a validator that checks an implementation module
against a behaviour module. Three concerns, three entry points:

- **Discovery.** What behaviours does a given implementation
  module claim to implement? Walks `-behaviour(M).` /
  `-behavior(M).` attributes.
- **Surface extraction.** What callbacks does a given behaviour
  module declare, and which are optional? Walks `-callback`
  attributes and the `-optional_callbacks([Name/Arity, ...])`
  attribute.
- **Validation.** Given an implementation `Module` and a
  `CallbackSurface`, are all required callbacks exported with
  the right arities? Which optional callbacks are present?

The crate is generic over *any* behaviour, not just OTP's
standard set (`gen_server`, `gen_statem`, `gen_event`,
`supervisor`, `application`). Tool builders pass in the
behaviour module's `Module` value (parsed via `erly-erl-ast`
from a Dbgi blob); this crate extracts the canonical surface
from there. No hardcoded OTP-version-specific tables; the
behaviour module's own `-callback` attributes are the
authoritative reference, version-accurate by construction.

References:

- `~/github/erlang/otp/lib/stdlib/src/gen_server.erl`:
  - `-callback` attributes lines 315-660 (the canonical
    callback surface for `gen_server`)
  - `-optional_callbacks([...])` line 662-664
- `~/github/erlang/otp/erts/doc/guides/absform.md`:
  `-behaviour` and `-callback` shapes
- `~/github/erlang/otp/lib/compiler/src/compile.erl`:
  the compiler emits warnings for missing required
  callbacks; we surface the same information as a typed
  result rather than as a warning string

This is a phase 8 analysis crate. Callers include HCR-safety
tooling (knowing whether a `code_change/3` callback is present
gates the upgrade path), linters, documentation generators, and
LSP completion providers for behaviour-implementing modules.

## Scope

### Crate-wide shape

```text
// Discovery: what behaviours does the impl claim?
pub fn discover_behaviours(module: &Module) -> Vec<DeclaredBehaviour>;

pub struct DeclaredBehaviour {
    /// Behaviour module name (e.g. `gen_server`).
    pub name: Atom,
    /// The attribute-name spelling actually used in source
    /// (`behaviour` or `behavior`); preserved so callers
    /// rendering back to source round-trip the spelling.
    pub attribute_atom: Atom,
}

// Surface extraction: what callbacks does the behaviour declare?
pub fn extract_callback_surface(
    behaviour_module: &Module,
) -> CallbackSurface;

pub struct CallbackSurface {
    /// Behaviour module name.
    pub behaviour: Atom,
    /// All `-callback Name(...) -> ...` declarations, by
    /// `(name, arity)`. Order preserved from source.
    pub callbacks: Vec<CallbackDecl>,
    /// `(name, arity)` pairs declared optional via
    /// `-optional_callbacks([...])`.
    pub optional: Vec<FunRef>,
}

pub struct CallbackDecl {
    pub name: Atom,
    pub arity: u32,
    /// Function-type clauses, one per `;`-separated clause in
    /// the source `-callback`. Carried verbatim from
    /// `erly-erl-ast::FunctionType` so callers that need the
    /// argument / return type structure can pattern-match.
    pub clauses: Vec<FunctionType>,
}

// Validation: check an impl against a surface.
pub fn validate(
    impl_module: &Module,
    surface: &CallbackSurface,
) -> Validation;

pub struct Validation {
    /// Behaviour the impl was checked against.
    pub behaviour: Atom,
    /// Required callbacks missing from the impl's exports.
    pub missing_required: Vec<FunRef>,
    /// Required callbacks present in the impl's exports.
    pub present_required: Vec<FunRef>,
    /// Optional callbacks present in the impl's exports.
    pub present_optional: Vec<FunRef>,
    /// Optional callbacks not present in the impl. Surfaced
    /// for completeness; callers needing only a "is the
    /// impl complete?" check can ignore this field.
    pub absent_optional: Vec<FunRef>,
}

impl Validation {
    /// Convenience: true iff `missing_required` is empty.
    pub fn is_complete(&self) -> bool;
}

// Re-exports.
pub use erly_erl_ast::{FunRef, FunctionType, Module};
pub use erly_symbols::Atom;
```

`Atom` joins the `erly-erl-ast` group for the same reason:
`CallbackDecl::name` and `DeclaredBehaviour::name` are `Atom`s, and a
caller reading them should not need a direct `erly-symbols`
dependency.

### Discovery

`Form::Behaviour { name, attribute_atom, .. }` is what
`erly-erl-ast` produces for both `-behaviour(M).` and
`-behavior(M).`. `discover_behaviours` walks the module's
forms and collects every `Behaviour` form's name. Order is
preserved (a module declaring multiple behaviours via
multiple `-behaviour` attributes should surface them in
declaration order).

Modules without any `-behaviour` attribute return an empty
`Vec`. No error variant: the absence of a behaviour
declaration is not an error condition.

### Surface extraction

A behaviour module is just an Erlang module whose forms
include `-callback` attributes. `erly-erl-ast` already
surfaces these as `Form::Spec { target: SpecTarget::Callback,
name, arity, clauses, .. }` (per the existing crate's `Form`
enum). `extract_callback_surface` walks for those.

`-optional_callbacks([Name/Arity, ...])` is *not* a
recognised top-level attribute in `erly-erl-ast`'s `Form`
enum; it surfaces as `Form::WildAttribute { name:
Atom("optional_callbacks"), value: Term, .. }` where `value`
is a `Term::List` of `{Atom, Integer}` 2-tuples in the
canonical fun-reference shape. The extractor recognises this
attribute by name and decodes the value into `Vec<FunRef>`.

The behaviour module's own name is taken from
`module.name` (already extracted by `erly-erl-ast`'s
`Module` shape).

If the behaviour module has no `-callback` attributes at
all, `callbacks` is empty (not an error: some "behaviour"
modules are minimal).

### Validation

`validate` walks the impl module's `Form::Export` forms to
build the set of exported `(name, arity)` pairs. Then for
each `CallbackDecl` in the surface:

- If the callback is in the optional set: classify as
  `present_optional` or `absent_optional` based on the
  impl's exports.
- Otherwise (required): classify as `present_required` or
  `missing_required`.

The validator does *not* check that exports come from a
`Form::Function` (i.e. that the function is actually
defined). The `-export` attribute is the load-time
contract; an exported-but-undefined function fails at
compile time and never reaches Dbgi. Trust the form list.

### Behavioural guarantees

1. **No hardcoded OTP behaviour table.** The canonical
   callback surface comes from the behaviour module's own
   `-callback` attributes. OTP-version-accurate by
   construction; no maintenance burden when OTP adds a new
   optional callback.
2. **Generic over any behaviour.** The crate handles user-
   defined behaviours (e.g. `cowboy_handler`,
   `ranch_protocol`, `gen_mod`) the same way it handles
   OTP standard ones. Tool builders pass in the behaviour
   module's parsed forms.
3. **`behaviour` / `behavior` spelling preserved.**
   `DeclaredBehaviour::attribute_atom` carries the spelling
   actually used so callers rendering back to source
   round-trip cleanly.
4. **Multi-behaviour impls supported.** A module declaring
   two behaviours yields two `DeclaredBehaviour` entries;
   callers run `validate` once per behaviour.
5. **Callback `clauses` carried verbatim.** Each
   `CallbackDecl` carries its full `Vec<FunctionType>` so
   callers needing argument-type or return-type
   information have it without a second pass through the
   forms. Per-clause content fidelity (args / result /
   constraints / anno) is asserted directly by the
   `single_callback_clause_content_preserved` and
   `multi_clause_callback_clause_contents_preserved` tests
   in `tests/surface_extraction.rs`, alongside the
   indirect coverage through `erly-erl-ast`'s typed tests
   and the real-fixture round-trip.

## Out of scope

### Out of domain

- **Behaviour module discovery from disk.** The crate takes
  parsed `Module` values; loading `.beam` files and lifting
  them through `erly-beam-format` + `erly-erl-ast` is the
  caller's responsibility, or a future composition crate
  that owns the load-and-extract pipeline.
- **Callback type validation.** Checking whether a
  callback's implementation conforms to its declared
  `-callback` type signature (Dialyzer-style success-typing
  of the body, or structural equivalence of the impl's
  `-spec` clauses against the `-callback` clauses) is
  type-system work. It lives in `erly-types`, the
  workspace's type home; this crate's validator checks
  `(name, arity)` membership only.
- **Inferring behaviours from callback patterns.** Some
  tools guess behaviour membership from "this module exports
  init/1 and handle_call/3, so it's probably a gen_server."
  That's a heuristic; this crate sticks to declared
  `-behaviour` attributes.
- **Reporting unused exports.** A function exported but not
  in any behaviour's surface is fine: modules export
  their public API alongside callbacks. Filtering those
  out is a separate caller concern.
- **Salsa, async, logging.** Sans-io per ADR 0002. No
  incremental adapter at v0.1.

### Speculative ergonomics (wait for a caller)

These are convenience layered on an already-complete
functional surface (extraction + validation), not in-domain
gaps. Per `scope-and-completeness.md`, speculative
ergonomics may wait for a caller to justify their shape;
the functional surface itself is not missing anything.

- **Catalogue helper for the OTP standard set.** A
  convenience `otp_standard_surfaces() -> HashMap<Atom,
  CallbackSurface>` would let tool builders skip the
  load-the-behaviour-module step for the five standard
  behaviours. The functional capability is already
  complete: `extract_callback_surface` on the real
  `gen_server.beam` (which tool builders already have,
  since the same OTP install compiled the impl module
  under validation) yields the surface. A pre-baked
  catalogue is sugar over that one call, and building it
  would require per-OTP-version snapshots, the maintenance
  cost the core design deliberately avoids. If a caller
  shows the single-call path is friction, the surfaces
  would come from the `multi-otp-fixtures` infrastructure,
  not a hardcoded table.
- **Callback-arity drift detection across OTP versions.**
  A diff helper comparing two `CallbackSurface` values
  (e.g. the gen_server surface from OTP 27 vs OTP 28).
  `CallbackSurface`'s fields (`behaviour`, `callbacks`,
  `optional`) are all public and complete, so a
  release-validation caller diffs two extracted surfaces
  directly in a few lines. A built-in diff is convenience
  sugar over an already-complete surface.

## Definition of done for v0.1

- `DeclaredBehaviour`, `CallbackSurface`, `CallbackDecl`,
  `Validation` types with the documented fields.
- Three entry points (`discover_behaviours`,
  `extract_callback_surface`, `validate`) implemented.
- `Validation::is_complete` convenience method.
- Re-exports of `FunRef`, `FunctionType`, `Module` from
  `erly-erl-ast`.
- Unit tests cover:
  - `discover_behaviours`: zero, one, multiple `-behaviour`
    declarations; both `-behaviour` and `-behavior`
    spellings preserved.
  - `extract_callback_surface`: zero, one, multiple
    `-callback` attributes; `-optional_callbacks` present /
    absent; multiple `-optional_callbacks` declarations
    merged; malformed `-optional_callbacks` value
    (non-list, list with non-FunRef elements) handled
    gracefully (skip malformed entries; do not panic).
  - `validate`: all required present (`is_complete` true);
    one required missing (specific entry in
    `missing_required`); optional present (in
    `present_optional`); optional absent (in
    `absent_optional`); export with non-callback name
    (ignored, not in any output).
- Real-fixture tests against a curated corpus of OTP
  behaviour modules. The exact callback counts and names
  below are properties of the `mise.toml`-pinned OTP
  release's `gen_server.beam` / `supervisor.beam`, not
  crate-level constraints; the crate is version-accurate
  by construction (callbacks come from the behaviour
  module's own forms).
  - Extract the gen_server callback surface from the real
    OTP `gen_server.beam` (committed fixture). For the
    pinned OTP release, assert 9 callbacks, with `init/1`,
    `handle_call/3`, `handle_cast/2` required and
    `handle_info/2`, `handle_continue/2`, `terminate/2`,
    `code_change/3`, `format_status/1,2` optional.
  - Same shape for `supervisor.beam` (real OTP module,
    no parse blocker): assert `init/1` is the sole
    callback (and required).
  - Validate a hand-rolled minimal `gen_server` impl
    (committed test fixture) against the extracted
    callback surface: `is_complete` true; specific
    optional-callback presence as expected.
  - Validate a deliberately-incomplete `gen_server` impl
    (missing `init/1`): `is_complete` false;
    `missing_required` contains `init/1`.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`.
- All five workspace gates green.
- Scope-doc Status set to `ready`; per-crate at-a-glance
  row in `02-roadmap.md` updated.

## Trust model

Inputs are parsed `Module` values from `erly-erl-ast`
(which validated the wire shape at the format-crate
boundary). This crate trusts its inputs structurally;
no DoS hardening, no adversarial-input expectations.
Same-access caveat per the project default.

## Performance budget

- **Workload.** Per-validation: walk a module's forms
  twice (once for behaviours, once for exports / functions
  during validation). Surface extraction: walk a behaviour
  module's forms once. Module sizes range from ~10 forms
  (a small gen_server) to ~200 forms (a large stdlib
  behaviour like `gen_statem`).
- **Budget.** Under 100 microseconds per
  `extract_callback_surface` call on a typical behaviour
  module; under 50 microseconds per `validate` call.
  Bounded by `Vec` walks; no allocation per form beyond
  the result `Vec`s.
- **Benchmarks.** Deferred-with-trigger per ADR 0015.
  Trigger is a workload that validates hundreds of
  behaviour-implementing modules per second (e.g. a
  release-wide linter sweep).

## Test strategy

- **Discovery unit tests** (`tests/discovery.rs`, 7 tests):
  hand-constructed `Module` values via `erly-erl-ast`'s public
  API; assert behaviour-attribute discovery output shapes.
- **Surface extraction unit tests**
  (`tests/surface_extraction.rs`, 13 tests): assert each
  surface-extraction entry-point output shape per the DoD
  bullets.
- **Validation unit tests** (`tests/validation.rs`, 7 tests):
  assert each validation entry-point output shape.
- **Real fixtures** (`tests/realfixture.rs`, 9 tests):
  committed `.beam` files under `crates/erly-behaviours/
  tests/fixtures/`:
  - `gen_server.beam` (copied from OTP stdlib)
  - `supervisor.beam` (copied from OTP stdlib)
  - `minimal_gen_server.beam` (hand-written; minimal valid
    impl; compiled in fixture-gen step)
  - `incomplete_gen_server.beam` (hand-written; missing
    `init/1`; compiled in fixture-gen step)
  Test asserts validation results per the DoD bullets.
  Fixtures regenerate via `cargo xtask gen-behaviours-fixtures`.
- **Inline surface tests** (`src/surface.rs`, 3 tests):
  `BehaviourSurface` extraction utility coverage.
- **No oracle.** Per ADR 0010 (view-crate inheritance
  criterion), this crate is a typed projection over
  `erly-erl-ast`'s `Module` value; the abstract-format
  oracle in `erly-erl-ast` carries the wire-shape
  coverage. The behaviour-extraction projection is
  exercised by real-fixture validation against actual
  OTP behaviour modules.

## Runtime stance

`Send + Sync + 'static`; sans-io per ADR 0002. Pure data
+ pure walkers. Std-only at the public surface plus
`erly-symbols`, `erly-erl-ast`, and `erly-etf`. No async, no salsa,
no logging.

## Open questions

1. **Behaviour-supplied default callbacks.** OTP 27+
   `gen_server` documents default implementations for
   several optional callbacks (`handle_info/2`,
   `format_status/1`, etc.; see `gen_server.erl:404-408`
   and `:648-650`), provided by the behaviour module's
   runtime body when the impl does not export them. The
   validator's `present_optional` / `absent_optional`
   fields surface presence; whether to also model "absent
   optional, but a runtime default exists" is open. The
   blocker is not the data path: the realfixture parses
   real `gen_server.beam` end-to-end (the prior
   variable-module fun gap in `erly-erl-ast` that once
   blocked fixture parsing is resolved). The blocker is
   that runtime defaults are behaviour-specific semantics.
   Which optional callbacks carry a default is a property
   of the behaviour module's runtime code and its `-doc`
   prose, not of its `-callback` / `-optional_callbacks`
   declarations, so a crate that is generic over any
   behaviour cannot extract it from the forms alone. A
   caller wanting this composes the `absent_optional`
   field with behaviour-specific knowledge.
2. **Cross-behaviour conflict detection.** A module
   declaring multiple behaviours where two behaviours
   define a callback with the same name but different
   arities (or different required-ness) is currently
   surfaced as two independent `Validation` results.
   A consolidated `Validation` shape that classifies
   conflicts ("ambiguous: required by A, optional by B")
   would help linters; v0.1 leaves the join to the
   caller, since per-behaviour validation is already
   complete and the join is a few lines over two results.

## Notes on design choices

- **No hardcoded OTP table.** Every alternative we
  considered (committed JSON / TOML snapshots, generated
  Rust constants, runtime-loaded fixtures) had OTP-version
  drift as the failure mode. Runtime extraction from the
  behaviour module's own forms is the only design that
  cannot drift, by construction. The cost is "tool builders
  must have OTP available"; they already do, since the
  same OTP install is what compiled the impl module they're
  validating.
- **`Validation` carries both presence and absence
  fields.** A caller answering "is this impl complete?"
  uses `is_complete()`. A linter wanting to suggest
  optional callbacks the impl could implement reads
  `absent_optional`. Carrying both costs nothing (Vec
  pointers are cheap); choosing one shape over the other
  forces the caller to recompute.
- **Re-exports of `FunRef`, `FunctionType`, `Module`.**
  Callers using `erly-behaviours` are working with
  callback surfaces and behaviour validations; needing to
  also depend on `erly-erl-ast` to get the basic types
  is unnecessary friction. Re-exports keep the caller
  surface narrow.
- **`-optional_callbacks` parsing drops malformed lists
  wholesale.** A list whose elements are not all
  `{Atom, NonNegInt}` 2-tuples is discarded in its
  entirety; no entries are appended to `optional`. OTP's
  `erl_lint:optional_callbacks/3` and
  `erl_internal:get_optional_callbacks/1` both gate on
  `is_fa_list/1`, which atomically rejects the entire
  list if any element fails (`% ignore others`, no
  warning). We mirror that posture: malformed lists are
  dropped wholesale, not partially preserved. See
  `erl_lint.erl:4278-4285` and `:4301-4303`.
