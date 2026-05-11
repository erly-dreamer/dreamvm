# 0019: Canonical MFA identity type in rizer-symbols

Status: Accepted
Date: 2026-05-11

## Context

ADR 0004 establishes that identity types live once in `rizer-symbols`.
ADR 0011 adds the enumeration discipline: a consolidation sweep must
cover every crate with a local copy before it ships; partial sweeps are
not allowed.

A workspace-wide search for `struct.*Mfa` surfaces the following
independent definitions:

- `rizer-fprof::FprofMfa { module: Atom, function: Atom, arity: u32 }`
  -- derives `Debug, Clone, PartialEq, Eq, Hash`. No serde yet.
- `rizer-eprof::EprofMfa { module: Atom, function: Atom, arity: u32 }`
  -- derives `Debug, Clone, PartialEq, Eq, Hash`; serde behind feature
  flag (direct derive, no invariants to validate).
- `rizer-cprof::CprofMfa { module: Atom, function: Atom, arity: u32 }`
  -- derives `Debug, Clone, PartialEq, Eq, Hash`; serde behind feature
  flag.
- `rizer-trace-events::Mfa { module: Atom, function: Atom, arity_or_args: MfaArgs }`
  where `MfaArgs` is `Arity(u32) | Args(Vec<Term>)` -- derives
  `Debug, Clone, PartialEq, Eq`; serde behind feature flag.
- `rizer-process-info::Mfa { module: Atom, function: Atom, arity: u8 }`
  -- derives `Debug, Clone, PartialEq, Eq`. No Hash. Arity is `u8`.

The first three are structurally identical and differ only in crate-local
names. All three carry a `to_mfa_string()` method that delegates to
`rizer_symbols::push_atom_name` and formats `module:function/arity`.

The trace-events type is superficially similar but the `arity_or_args`
field makes it a different semantic concept: a combined call-description
that carries either the arity or the runtime argument list, depending on
which trace flag was active when the event was emitted. The arity-only
half is an identity-type concern; the args-list half is a trace-events
concept.

`rizer-process-info::Mfa` uses `arity: u8` (OTP's documented bound for
`erlang:fun_info/2`) rather than `u32`. The difference is intentional:
`u32` in the profiler crates reflects the text-log parser being
permissive on unusual input; `u8` in process-info reflects the wire
decoder knowing OTP's bound is enforced by the runtime. The canonical
type must resolve this.

Two further crate-local shapes are explicitly out of scope for this
consolidation:

- `rizer-boot-script::Mfa { module, function, args: Vec<Term> }` --
  an MF/args triple (no arity field); the boot-script instruction
  semantics carry argument lists, not arity. Out of domain.
- `rizer-crashdump::MfaArgs<'a>` and
  `rizer-crashdump-engine::OwnedMfaArgs` -- spawn-as triples that
  carry either source text or a numeric arity. Domain-specific; the
  source-text arm makes them crashdump shapes, not identity types.
  Out of domain.

**Display format.** The three profiler crates all implement `Display` by
delegating to `to_mfa_string()` / `push_atom_name`, producing
`module:function/arity` with Erlang-convention atom quoting. The
canonical type ships with exactly this `Display` impl. Erlang is the
canonical reference for the type lattice (CLAUDE.md); the foundation
type's display is Erlang-canonical. Dialect-aware rendering (Elixir's
`Foo.Bar.baz/0`, Gleam's `mod/sub.init/0`) is `rizer-dialect`'s
job and out of scope here; the foundation type has one display, the
Erlang one.

**Arity field width.** The canonical type uses `u32`. The profiler
crates used `u32` deliberately (text-log parsers, where a
robustness-by-widening choice was explicit). `rizer-process-info` uses
`u8`. A canonical foundation type should not be narrower than the
widest legitimate use; `u32` is the permissive choice and matches the
existing three-crate consensus. Process-info (wire decoder, enforced
bound) can assert or document the effective `u8` bound at its own
layer without the foundation type baking in that assumption.

**Hash.** `FprofMfa` and `EprofMfa` and `CprofMfa` all derive `Hash`.
`rizer-trace-events::Mfa` does not (its `MfaArgs::Args(Vec<Term>)` arm
is `Hash` today -- `Term` derives `Hash` -- but the combined struct did
not derive it). The canonical `Mfa` is arity-only, so `Hash` is
straightforward to derive. `MfaArgs` (staying in trace-events) can
derive `Hash` independently; no cascade blocks the canonical type.

## Decision

Add `rizer_symbols::Mfa` to `rizer-symbols`:

```rust
/// A `{Module, Function, Arity}` identity triple.
///
/// Arity is `u32` for parser permissiveness; OTP's enforced bound is 255
/// (fits `u8`), but text-log producers can emit any non-negative integer
/// and the canonical type does not truncate.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Mfa {
    pub module: Atom,
    pub function: Atom,
    pub arity: u32,
}
```

Fields are `pub`. No constructor beyond struct literal syntax is
required: there are no invariants to validate (any `(Atom, Atom, u32)`
triple is a valid MFA). Serde derive is direct (no `try_from` wrapper)
per ADR 0014's selection rule: structural shape is the only invariant.
`#[non_exhaustive]` is not added pre-1.0 (ADR 0007).

`Display` uses `push_atom_name` for module and function, producing
`module:function/arity` in Erlang-canonical form. This matches the
existing `EprofMfa::to_mfa_string` and `CprofMfa::to_mfa_string`
implementations, which become redundant once the consolidation lands.

`PartialOrd + Ord` are derived (component-wise: module, then function,
then arity). Consistent with `FunctionRef`, which also derives Ord for
use as a `BTreeMap` key.

**Per-crate migration shape:**

- `rizer-fprof`: delete `FprofMfa`; replace with
  `pub use rizer_symbols::Mfa as FprofMfa;` during the transition
  window, then drop the re-export in the same commit (the crate-local
  name is not in any downstream Cargo.toml; tool builders reach for
  the MFA via `FprofMfaArgs::Arity(mfa)` already). Internal uses
  update to `rizer_symbols::Mfa`.
- `rizer-eprof`: delete `EprofMfa`; `pub use rizer_symbols::Mfa;`
  re-exported from the crate root for consumers importing the old path.
  The `to_mfa_string` inherent method disappears; `Display` on the
  canonical type subsumes it.
- `rizer-cprof`: same shape as eprof.
- `rizer-trace-events`: `Mfa` is replaced. The `arity_or_args: MfaArgs`
  field disappears from the type. Call-event consumers that needed the
  args variant now carry an `Mfa` (for arity events) alongside a
  `MfaArgs` when the args form is present. The updated
  `rizer-trace-events::Mfa` becomes `pub use rizer_symbols::Mfa;`.
  `MfaArgs { Arity(u32), Args(Vec<Term>) }` stays in `rizer-trace-events`
  as a standalone type -- it is the trace-events layer's concept.
- `rizer-process-info`: `Mfa` is replaced with `rizer_symbols::Mfa`.
  Process-info's `arity: u8` narrows to `u32` at the type level;
  the wire decoder asserts the decoded value fits `u8` before storing
  and continues to enforce the OTP arity bound, but the stored field
  is now `u32`. This is a value-range widening, not a semantic change.

**`MfaArgs` stays in `rizer-trace-events`.** The args-list variant is
a trace-events concept: it exists because trace events can carry the
actual argument terms, not just the arity. `rizer-symbols` carries only
`Mfa`. The trace-events surface becomes: `pub use rizer_symbols::Mfa;`
for the identity part, plus the local `MfaArgs` enum for the args-vs-
arity discriminator.

**Migration is one coordinated commit** per ADR 0011's enumeration
discipline. All five in-scope crates (`rizer-fprof`, `rizer-eprof`,
`rizer-cprof`, `rizer-trace-events`, `rizer-process-info`) land
together. The commit message enumerates each crate and its
pre-consolidation state.

`rizer-crashdump-engine::OwnedMfaArgs` (rizer-tools side) is out of
domain and does not migrate. When (and if) the tools workspace picks up
the canonical `Mfa`, that is a rizer-tools-level decision; it does not
block the rizer-workspace consolidation.

## Consequences

**Gains.**
- A single `rizer_symbols::Mfa` flows through profiler crates, trace
  events, and process-info without conversion noise. A tool builder
  composing `rizer-fprof` + `rizer-trace-events` no longer converts
  between structurally identical types.
- `Display` is consistent across all consumers: `module:function/arity`
  with Erlang atom-quoting, defined once.
- ADR 0004 is enforced: the workspace has one MFA identity type.
- `Hash + Ord` are available on the canonical type from day one,
  matching the derives that the existing three profiler types already
  carry.

**Costs.**
- Consumers using the old crate-local names (`FprofMfa`, `EprofMfa`,
  `CprofMfa`) break at the consolidation commit. Acceptable pre-1.0
  (ADR 0007; no external consumers, no semver obligation).
- `rizer-trace-events` consumers that destructured `Mfa {
  arity_or_args }` break. The post-consolidation shape separates the
  arity-only identity part (`rizer_symbols::Mfa`) from the
  args-discriminator part (`MfaArgs`). Consumers must be updated at
  the same commit.
- The `to_mfa_string` inherent methods on `EprofMfa` and `CprofMfa`
  disappear. `format!("{}", mfa)` via `Display` is the replacement.
  Internal call sites are trivial to update; the commit handles them.
- `rizer-process-info`'s `arity` field widens from `u8` to `u32`.
  Existing code that stored or matched on the `u8` field needs updating
  within the crate; the external shape change is a pre-1.0 break.

**Forecloses.**
- Reintroducing a per-crate MFA type requires a new ADR with a real
  justification. The existing enumeration in this ADR is the
  baseline; any subsequent "this crate needs its own MFA" claim must
  explain why `rizer_symbols::Mfa` is insufficient and what the crate-
  local variant adds that warrants forking the identity type.
- Dialect-aware `Display` (Elixir, Gleam forms) on `rizer_symbols::Mfa`
  is foreclosed. That surface belongs to the forthcoming `rizer-dialect`
  crate. Adding it to `rizer-symbols` would violate the foundation
  crate's scope and couple it to dialect knowledge.
- A `u8` arity on the canonical type is foreclosed. The `u32` choice
  is intentional and documented above.

## Notes

**Consumers and their migration shape:**

| Crate | Pre-consolidation type | Post-consolidation |
|---|---|---|
| `rizer-fprof` | `FprofMfa { module, function, arity: u32 }` | `pub use rizer_symbols::Mfa;` |
| `rizer-eprof` | `EprofMfa { module, function, arity: u32 }` | `pub use rizer_symbols::Mfa;` |
| `rizer-cprof` | `CprofMfa { module, function, arity: u32 }` | `pub use rizer_symbols::Mfa;` |
| `rizer-trace-events` | `Mfa { module, function, arity_or_args: MfaArgs }` | `pub use rizer_symbols::Mfa;` + local `MfaArgs` |
| `rizer-process-info` | `Mfa { module, function, arity: u8 }` | `pub use rizer_symbols::Mfa;` |

**Explicit exceptions (out of domain, not consolidated):**

- `rizer-boot-script::Mfa` -- carries `args: Vec<Term>`, no arity
  field. The boot-script `apply/3` semantics make argument-list
  carriage the defining feature; this is not an identity type.
- `rizer-crashdump::MfaArgs<'a>` -- borrowed spawn-as triple with
  `MfaArgsKind { Source(&'a str) | Arity(u8) }`. Domain-specific
  to crash-dump parsing; the source-text arm places it out of domain.
- `rizer-crashdump-engine::OwnedMfaArgs` -- owned counterpart of the
  above. Same reasoning; rizer-tools side.

**`MfaArgs` in `rizer-trace-events` after consolidation.** The enum
keeps its existing `Arity(u32) | Args(Vec<Term>)` shape. It can derive
`Hash` (both `u32` and `Term` are `Hash`) if a containing struct needs
it. No cascade issue blocks the canonical `Mfa` from deriving `Hash`.
