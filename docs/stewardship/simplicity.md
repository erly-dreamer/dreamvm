# Simplicity

Clarity is a constraint, not an aspiration. Reader-cost compounds;
abstraction earns its place; the layer rule is load-bearing.

## Readability wins ties

When two implementations are roughly equal on other axes
(correctness, performance, surface area), the more readable one
wins. "Roughly equal" does real work here: a 5% perf win does not
justify cryptic code; a 10x perf win on a hot path does.

The reader is the next agent (human or AI) opening the file. They
do not have the conversation that led to the current shape; the
code has to carry the meaning.

## Local complexity beats global complexity

Cohesion across a file beats brevity of any one file. A function
that does three related things and reads top-to-bottom is better
than three functions in three files that the reader has to navigate
between.

The bar shifts at module / crate boundaries: at boundaries,
explicit interfaces win over implicit coupling.

## Abstraction earns its place

The rules:

- **3 similar lines** is better than a premature abstraction.
- **3rd use** earns consideration of an abstraction, not commitment.
- **Single-user abstraction** = costume. The "reusable" helper with
  one caller is harder to read than the inline code; it pretends
  to factor what is not yet factored.
- **Zero-user abstraction** is worse. Generics, traits, and
  parameterizations that no consumer needs add reader cost for no
  benefit.

"We might need this someday" is a reason **not** to extract, not
a reason to extract. Future flexibility is paid for in present
clarity; the trade is usually wrong.

## Layer cuts are load-bearing

The layer rule (ADR 0001, enforced by `cargo xtask check-layers`)
is not a tooling exercise -- it is the spine of DREAM's
architecture. When the layer rule is fighting you, the signal is
"this dep needs to move," not "xtask needs an exception."

Same-layer DAGs are allowed (no upward edges), but the review
question is real: do these crates share *types* (suggests the type
belongs in a lower layer) or do they share *services* (one
consumes another's API)? Mistaking one for the other is how layers
silently rot.

## Identity types live once

`AtomId`, `Pid`, `Ref`, `Port`, `NodeName` are canonical in
`erly-symbols`. DREAM's `dreamvm-term::AtomIndex` *wraps*
`erly_symbols::AtomId` with in-VM packing; it does not redefine
identity. Forks of identity types are rejected; the rule is per
ADR 0004 and applies regardless of how attractive a parallel
representation looks.

## Functional flavor

Where Rust supports it cleanly:

- **Pure functions where possible.** Side effects at module
  boundaries, pure computation inside.
- **Immutable by default.** `let` over `let mut`; `&` over `&mut`.
  The pattern compiles down the same; the reader sees the intent.
- **Sum types over flag-state machines.** An `enum
  ExecutionState { Running, Yielded, Trapped }` is clearer than
  three booleans the reader has to spelunk for the invalid
  combinations of.
- **Errors as values.** `Result<T, E>` over exceptions or sentinel
  values. The Rust idiom carries; we don't subvert it.
- **`panic!` only for invariant violations.** Not for "user did
  something weird"; not for "feature not implemented yet." A
  panic is "DREAM's code is wrong."

## Dead code

Pre-1.0, dead variants, unused fields, and unused functions get
**deleted**, not kept. The 1.0 sweep is the moment to harden;
until then, unused code is rot.

If a variant is "for the future" and the future is six months out,
delete it. Adding it back when the future arrives is cheap; living
with it now is reader cost compounding.

## `#[allow(dead_code)]`

Almost never. The exceptions:

- A test helper that real tests will use but the current batch
  hasn't yet -- and the helper is in `tests/` not `src/`.
- A debugging field on a struct used only via `Debug` formatting
  (and even then, prefer to expose it).

`#[allow(dead_code)]` on a variant of a public enum is a signal
the variant doesn't belong yet. Delete it.

## Documentation as code's pair

Doc comments on public items: yes. Doc comments that paraphrase
the signature: no.

```rust
// Bad -- restates the signature.
/// Returns the atom index for `name`.
pub fn intern(name: &str) -> AtomIndex;

// Good -- names the contract, the cost, the invariant.
/// Returns the canonical AtomIndex for `name`, interning if absent.
///
/// O(1) average on the lookup path; allocates on first intern.
/// Concurrent calls with the same `name` return the same index.
pub fn intern(name: &str) -> AtomIndex;
```

Crate-level docs are required (`//!` in `lib.rs`); they answer
"what is this crate, what does it own, what doesn't it own." Per-
function docs are required for public items; module-level docs
where the module is a meaningful boundary.

## Naming

- **Identifier names match concept names from the design docs.**
  If the design says `Repr`, the code says `Repr`. Synonyms are
  reader cost.
- **No abbreviations without a glossary.** `BifRef` is fine
  (`BIF` is a defined acronym in BEAM); `BR` is not.
- **Field names match BEAM-source names where applicable.** If
  OTP's pid struct has `serial`, DREAM's wrapper has `serial`.
  Renaming "for clarity" obscures the OTP-source reference.

## Comments

Default: no comments. The signature, the name, the structure carry
the meaning. Comments are for the **why** that the reader cannot
recover from the code:

- Hidden invariants ("the caller holds the table lock here").
- Subtle constraints ("OTP truncates this to 16 bits; we must
  match").
- Workarounds for specific bugs (with a citation).
- Surprising behaviour with a reason.

Comments that paraphrase the code, restate the task, or
reference a PR / commit ("added for the X flow") are noise;
they belong in commit messages or PR descriptions, not in the
code.

## What this does not mean

- **Not "no abstractions."** Abstractions that earn their place
  via three or more callers, a clean boundary, and a reduction
  in total reader cost are welcome.
- **Not "no comments."** The right comment in the right place is
  high-leverage; the wrong comment in the wrong place is noise.
  The bar is whether the reader would be confused without it.
- **Not "always pure."** Side effects exist; they live at the
  module boundary where they are explicit.
