# 0027: Set-theoretic type lattice (arena BDD-manager, salsa-free)

Status: Accepted
Date: 2026-05-22

## Context

The analysis tier (`rizer-types`, `rizer-typesig`, `rizer-dataflow`,
`rizer-rules`, `rizer-checker`) has been `anticipated` on the roadmap
since phase 10. `rizer-types` is the keystone: a BEAM type representation
with the algebra a type-aware tool needs (subtyping, union/intersection/
negation, emptiness). It is the foundation every later analysis layer
stands on, and the most complex crate in the stack.

A reusable, production-grade BEAM type lattice already exists in the
sister project `diarizer`: a set-theoretic lattice in the
Castagna / Duboc / Petrucciani lineage (the same family as Elixir's
set-theoretic types), encoded with binary decision diagrams (BDDs). It
covers atoms, integer ranges, floats, bitstrings, tuples, lists (cons /
proper), maps (required / optional / rest), functions (Frisch arrow
tally), and user-types / opaques (with the in-module-transparent /
outside-opaque view rule). It is well-factored and exercised. Per
CLAUDE.md the projects may borrow code in either direction; diarizer is
not an authority rizer matches, but its lattice algebra is the right
starting point and reimplementing it from scratch would be wasteful.

Two forces shape how we adopt it:

1. **ADR 0003 (salsa is opt-in).** diarizer's lattice is salsa-interned
   to the bone: `Type<'db>` is `#[salsa::interned]`, the ops are
   `#[salsa::tracked]`, and `&'db dyn salsa::Database` threads through
   every operation. Foundation crates in rizer carry no salsa dependency.
   So this is a re-architecting, not a verbatim port.

2. **Performance.** Routing a set-theoretic lattice's interning through
   salsa is the *expensive* option for the hot path: per-construction db
   handle + revision bookkeeping, `'db` threaded through the innermost
   apply recursion, and -- in diarizer today -- no dedicated computed
   table (it leans on salsa's tracked-fn cache, which is heavier and
   revision-scoped than a BDD apply cache). A typesig fixpoint runs
   millions of lattice operations; this is the wrong place to pay salsa
   overhead. The maintainer has committed to a salsa-free design.

The two forces point the same way. Investigation confirmed the BDD code
is already structured around node-identity (a `Branch` holds child node
ids, not pointers), so swapping the interner backend is a localized
change to construction and caching, with the algebra untouched.

This crate is also the keystone of a broader direction (see
`docs/design/04-analysis-substrate.md`): the reusable analysis
*substrate* (lattice, a faithful unified IR, an IR-callgraph, signature
inference) is generic BEAM tool-building machinery that belongs in rizer
(future `erly-*` per `docs/design/00-overview.md`), while analysis
*policy* (rule definitions, severities, presentation) stays in an
analysis application like diarizer. The lattice API must therefore serve
*a* generic inference engine, not be reverse-engineered from one
consumer's call sites.

## Decision

`rizer-types` is a sans-io, salsa-free crate at layer 2 (depends only on
`rizer-symbols`). It implements the set-theoretic BDD lattice as a
**self-contained BDD manager**:

- **Types are arena indices.** `Type` is a `Copy` newtype over a `u32`
  index into a `TypeCtx`. Equality is index comparison; structural
  sharing is the unique-table's job. No `'db` lifetime, no salsa
  interner.
- **`TypeCtx` owns the tables and is passed explicitly.** It holds the
  unique-table (hash-cons: `BddNode -> Type`) and the computed-table
  (memoized apply results), both behind interior mutability so the ctx
  is borrowed `&TypeCtx` through the recursive algebra rather than
  `&mut`. No global interner (consistent with `rizer-symbols`'s
  `Arc<str>` no-global-interner precedent); no thread-local state (the
  `BddOpScope` expand-limit guard and the opaque-body table both move
  onto the ctx).
- **Identity from `rizer-symbols`.** Atoms are `rizer_symbols::Atom`;
  function/type identity uses `rizer_symbols::Mfa` / `TypeRef` /
  `ModuleRef`. The lattice defines no identity types of its own (ADR
  0004).
- **Operations are free functions over the ctx:** `ops::sup`,
  `ops::inf`, `ops::negate`, `ops::is_subtype`, `ops::is_empty`, plus
  the per-kind constructors on `TypeCtx`. Cross-call memoization is the
  computed-table on the ctx (a real BDD apply cache), not salsa.
- **The lattice ships without stdlib signatures.** The OTP / Elixir /
  Gleam standard-library signature corpus lives in a separate crate,
  `rizer-types-stdlib` (layer 3), generated against the `mise.toml`-
  pinned toolchain by `cargo xtask gen-types-stdlib` (no fabrication).
  This keeps the algebra crate lean and isolates the heavy generated
  data and its OTP-version lifecycle. `rizer-types` is "complete" as the
  lattice algebra; signature coverage is the stdlib crate's completeness
  bar.

## Consequences

**Gains.**
- The hot path pays no salsa cost: index equality, a Vec-backed arena, a
  purpose-built apply cache, no revision bookkeeping, no `'db` threading.
  This serves the diarizer performance goal directly.
- ADR 0003 is satisfied by construction; salsa never enters the rizer
  workspace on account of this crate.
- The lattice is a pure value algebra usable by any BEAM type tool
  (inference, an LSP hover, a spec suggester, a doc generator), not just
  a Dialyzer-style checker.
- Resolves roadmap open question #2 ("copy the BDD core out of diarizer
  or share a crate"): copy the *algorithm*, replace the *interner*, ship
  as rizer's own crate. No shared crate; the two will diverge.

**Costs.**
- It is a re-architecting, not a copy: every `Type::from_node(db, ..)`
  becomes `ctx.intern(..)`, the `'db` lifetime is removed throughout, the
  thread-locals move onto the ctx, and the salsa-tracked memoization is
  replaced by an explicit computed-table. Substantial mechanical work
  over ~6k LOC of algebra.
- No ADR-0008 differential oracle: a set-theoretic lattice is not an OTP
  format or protocol, so there is no OTP reference to differential
  against. Correctness rests on property tests of the lattice laws
  (commutativity / associativity / idempotence of `sup`/`inf`, De
  Morgan, `A <: B` iff `A & ~B` is empty, subtype reflexivity /
  transitivity) plus the ported diarizer test corpus. The OTP-faithful
  obligation lands on `rizer-types-stdlib` (signatures generated from
  real OTP), not on the algebra. (Differential against Elixir's
  `Module.Types.Descr` is noted as a future option, not a v0.1
  requirement; it is not a stable public API.)
- Arena ownership is the consumer's concern: a `Type` index is only
  meaningful against the `TypeCtx` that minted it. Pre-1.0 we document
  this and may add a debug-only ctx-id check rather than paying for a
  tagged handle in release builds.

**Forecloses.**
- A salsa-interned `Type` in `rizer-types`. If an incremental consumer
  ever wants salsa-interned types, that is a `-salsa` adapter's job (ADR
  0003), not a change to the foundation. With diarizer going salsa-free
  (`docs/design/04-analysis-substrate.md`), no such consumer is in view.
- A global type interner. The ctx is explicit; there is no ambient
  lattice state.
- Baking stdlib signatures into the algebra crate. Signature coverage,
  OTP-version drift, and the generator all live in `rizer-types-stdlib`.
