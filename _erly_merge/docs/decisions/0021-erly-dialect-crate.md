# 0021: erly-dialect -- consolidated language-dialect rendering

Status: Accepted
Date: 2026-05-11

## Context

Every tool that surfaces BEAM identifiers to a user must make a
rendering choice: should a Pid appear as `<0.42.0>` (Erlang shell)
or `#PID<0.42.0>` (Elixir iex)? Should an Elixir module appear as
`Elixir.Foo.Bar` (BEAM atom) or `Foo.Bar` (source alias)? Should
atoms be bare (`ok`) or colon-prefixed (`:ok`)?

`erly-symbols` already handles **language classification**: `ModuleRef`
carries the on-disk fact that an atom is Erlang, Elixir, or Gleam,
and `ModuleRef::from_atom` is the canonical classifier. What it does
not carry -- and correctly should not -- is any opinion about
**language-dialect rendering**: how to turn those types into
user-visible strings in a chosen language's conventions. That
opinion is not a property of an identity type; it is an application-
layer concern that belongs in a separate crate so foundation types
stay neutral.

Without a consolidation home for rendering, every tool that wants a
consistent output dialect reinvents a `Dialect` trait locally:

- `erly-crashdump-engine` (in the companion operator-toolkit repo)
  defines `trait Dialect` with `ErlangDialect` and `ElixirDialect`
  impls. `format_pid`, `format_port`, `format_atom`, `format_module`,
  `format_mfa`, plus internal helpers for map braces and term
  recursion.
- `erly-trace-blocking` (TRACE-SYM-080 in its brainstorming) needs the
  same. `erly-fprof`, `erly-eprof`, `erly-cprof` each face the
  same need the moment they produce user-visible output.

Each re-invention drifts slightly: different method names, different
`local_node` plumbing, different depth caps on term recursion.
Plumbing a user's `dialect = "elixir"` config through five
independent trait hierarchies is friction that compounds as the
toolbox grows.

The precedent for this shape is ADR 0003 (salsa adapter crates):
the foundation carries plain types; the opinion lives in a separate
crate that the foundation does not depend on. `erly-dialect` is the
dialect equivalent of `erly-symbols-salsa` -- it is the crate that
carries the rendering opinion so foundation types stay neutral.

## Decision

A new crate, `erly-dialect`, is created at **layer 3**. It depends
on `erly-symbols` (layer 1) and `erly-etf` (layer 2). Foundation
crates do not depend on `erly-dialect`. The dependency is
one-directional and the layer rule enforces it.

**`Dialect` is an enum**, not a trait.

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Dialect { Erlang, Elixir, Gleam }
```

Three variants. `Copy` because dialect is carried in config structs
and plumbed through call chains without ownership transfer overhead.
Optional `serde` feature per ADR 0014 (off by default). `FromStr` /
`Display` implemented so `"erlang"` / `"elixir"` / `"gleam"` round-
trip through config files without a custom parser.

A trait alternative was considered and rejected. A trait surface
invites arbitrary third-party implementations, which re-introduces
drift via different method signatures and different semantics for the
same dialect name. An enum surface is closed; adding a fourth dialect
is an ADR-gated enum variant, not an invisible impl. The rendering
conventions for Erlang, Elixir, and Gleam are not user-extensible;
they are facts about those languages.

**Formatter methods live on `Dialect`**, not on the foundation types.
The public surface:

```rust
impl Dialect {
    pub fn atom<'a>(&self, atom: &'a Atom) -> impl fmt::Display + 'a;
    pub fn module<'a>(&self, module: &'a ModuleRef) -> impl fmt::Display + 'a;
    pub fn function<'a>(&self, func: &'a FunctionRef) -> impl fmt::Display + 'a;
    pub fn mfa<'a>(&self, mfa: &'a Mfa) -> impl fmt::Display + 'a;
    pub fn pid<'a>(&self, pid: &'a Pid, local_node: Option<&'a NodeName>)
        -> impl fmt::Display + 'a;
    pub fn port<'a>(&self, port: &'a Port, local_node: Option<&'a NodeName>)
        -> impl fmt::Display + 'a;
    pub fn reference<'a>(&self, r: &'a Ref, local_node: Option<&'a NodeName>)
        -> impl fmt::Display + 'a;
    pub fn term<'a>(&self, term: &'a Term) -> impl fmt::Display + 'a;
}
```

Each method returns an opaque wrapper type (e.g. `AtomDisplay<'a>`,
`PidDisplay<'a>`) that implements `fmt::Display`. Wrapper types are
public so consumers can store a `PidDisplay<'a>` in a struct field
or a `Vec` without re-calling the method.

**`local_node` is per-call, not stored on `Dialect`.**

Storing the local node on `Dialect` would require a struct with a
`kind: DialectKind` + `local_node: Option<NodeName>` and forfeit
`Copy`. Per-call is consistent with the existing practice in
`erly-crashdump-engine` and is the right shape for tools that
format identifiers from multiple nodes in the same output. A tool
that always passes the same node can trivially wrap the call site.

**Term depth cap is 10.** *(Reversed 2026-07-31 -- see the amendment
at the end of this ADR. `MAX_TERM_DEPTH` no longer exists.)*

`erly-etf::Term` is a recursive enum. A `dialect.term(&term)` call
recurses into `List`, `Tuple`, and `Map` children. An adversarially
or accidentally deep term would cause unbounded stack growth without
a cap. The cap is set at 10, matching the established value in
`erly-crashdump-engine::display::MAX_TERM_DEPTH`. At depth >= 10
the formatter emits `...` for the truncated sub-term. The cap and
the truncation token are documented constants in the crate's public
API, not magic numbers.

**`dialect.mfa(&Mfa)` is the symmetric case to `dialect.function`.**

Once ADR 0019's `erly-symbols::Mfa` type lands, `erly-dialect`
adds `dialect.mfa(&Mfa)` for dialect-aware rendering of the
four-tuple `{module, function, args, arity}` shape. The method
follows the same `impl Display + '_` pattern. This is noted here
as the natural composition -- a consumer renders `Mfa` via `mfa` and
`FunctionRef` via `function`; the two methods coexist because the
identity types are distinct.

**All three dialects ship at v0.1.**

The Gleam dialect is the smallest specialisation. For Erlang-
primitive types (Pid, Port, Ref) Gleam has no widely-established
runtime convention; v0.1 emits Erlang-form fallbacks:
`<node.id.serial>` for Pid, `#Port<node.id>` for Port,
`#Ref<node.id0.id1>` for Ref. Module and function rendering are
specialized: `mod@sub` -> `mod/sub`, MFA as `mod/sub.function/arity`
to approximate Gleam source-ish syntax. This is a deliberate v0.1
choice, documented in the scope doc's Out-of-scope / Deferred section;
Gleam primitive rendering will be revisited when a Gleam-focused
consumer surfaces. Shipping Gleam at v0.1 is not a large burden and
avoids a `None` / error return for the Gleam case that callers would
have to handle.

**Foundation `Display` impls are unchanged.**

`Pid::fmt`, `Port::fmt`, `Ref::fmt` stay as they are (erly-debug
format: `<node.id.serial>`, `#Port<node.id>`, `#Ref<node.ids...>`).
`FunctionRef::fmt` stays as BEAM-canonical Erlang form. `erly-dialect`
is opt-in; consumers that do not depend on it pay no cost.

## Consequences

**New crate.** `erly-dialect` lands at layer 3 in the xtask layer
map. A scope doc at `docs/crates/erly-dialect.md` is required before
any dependents land, per ADR 0005.

**Companion toolkit migration.** `erly-crashdump-engine::display::Dialect`
is replaced by `erly_dialect::Dialect`. The trait impl surface
(`ErlangDialect`, `ElixirDialect`) is replaced by enum variant
dispatch. Method names align with the new API. This is a mechanical
migration; no behaviour changes for the Erlang and Elixir cases.

**Downstream tools.** Any tool that wants dialect-aware output takes
a `erly_dialect::Dialect` from config and calls `dialect.pid(...)`,
`dialect.module(...)`, etc. The plumbing pattern is uniform across
the toolbox: one dependency, one import, one method family.

**Differential oracle.** The Erlang and Elixir dialects' Pid and MFA
renderings can be oracle-tested against OTP-shell output and `iex
inspect/1` respectively. At v0.1, hand-curated test cases against
known OTP shell output are acceptable; a `cargo xtask gen-dialect-oracle`
subcommand following the ADR 0008 pattern is the target. The Gleam
dialect ships hand-curated test cases only at v0.1 (Erlang-form
fallbacks for primitives, dedicated tests for module / function
rendering). Per ADR 0008 / 0010, `erly-dialect` owns its oracle
because dialect rendering has dialect-encoder-equivalent bias risk --
tests against our own model cannot catch a systematically wrong
rendering.

**Forecloses.**

- Language-aware `Display` on foundation types directly. Foundation
  stays neutral per ADR 0003's precedent. A `Pid` is a `Pid`; its
  `Display` is the erly-debug format. A consumer wanting Elixir
  rendering depends on `erly-dialect`.
- A fourth dialect added without an ADR. The enum is closed. Adding
  a dialect is an enum variant, which means an ADR to justify it, an
  implementation with test coverage, and a scope-doc update. Dialects
  are facts about languages; they are not user-extensible hooks.
- Re-introducing per-tool `Dialect` traits after this ADR. The
  common-pitfalls section of `AGENTS.md` picks this up.

**Cross-dialect rendering matrix** (load-bearing; implementers should
treat this as a spec):

| Value | Erlang dialect | Elixir dialect | Gleam dialect |
|-------|---------------|----------------|---------------|
| Erlang atom `foo` | `foo` (bare, quoted if needed) | `:foo` | `foo` |
| Erlang atom `'Foo'` | `'Foo'` | `:'Foo'` | `'Foo'` |
| Elixir atom `Elixir.Foo.Bar` | `Elixir.Foo.Bar` | `Foo.Bar` | `Elixir.Foo.Bar` |
| Gleam atom `mod@sub` | `mod@sub` | `:mod@sub` | `mod/sub` |
| Erlang module `lists` | `lists` | `:lists` | `lists` |
| Elixir module `Elixir.Foo.Bar` | `Elixir.Foo.Bar` | `Foo.Bar` | `Elixir.Foo.Bar` |
| Gleam module `mod@sub` | `mod@sub` | `:mod@sub` | `mod/sub` |
| Local Pid (node matches or `nonode@nohost`) | `<0.42.0>` | `#PID<0.42.0>` | `<0.42.0>` |
| Remote Pid | `<node.42.0>` | `#PID<node.42.0>` | `<node.42.0>` |
| Port | `#Port<node.id>` | `#Port<node.id>` | `#Port<node.id>` |
| Ref | `#Ref<node.id0.id1>` | `#Ref<node.id0.id1>` | `#Ref<node.id0.id1>` |
| Map | `#{k => v}` | `%{k => v}` | `#{k => v}` |
| List | `[a, b]` | `[a, b]` | `[a, b]` |

Notes: "quoted if needed" follows Erlang atom-quoting rules (starts
with uppercase or `_`, or contains special characters). The Gleam
primitive fallbacks (Pid, Port, Ref, list, tuple, map) are Erlang-form
for v0.1 and are documented as such in the scope doc's Deferred section.

**Performance.** Formatting is inherently allocation-light when the
caller writes directly to a `Formatter`. The `impl Display + '_`
wrapper pattern defers allocation to the caller (who may be writing
to a `BufWriter` or a `String`). No benchmark is required at v0.1;
the crate's scope doc carries a `Benchmarks: don't be embarrassing`
entry per ADR 0015. A hot-path profile is the trigger.

## Notes

The `mfa` method is noted here but not fully specified until
ADR 0019's `Mfa` type lands. Implementors should stub it as
`todo!()` or gate it behind a compiler error until the dependency
is in the workspace.

The `ElixirDialect::format_module` stripping logic (remove `Elixir.`
prefix) is borrowed from `erly-crashdump-engine`'s
`ElixirDialect::format_module`. The bare-`Elixir` module atom (no
dot suffix) displays as `Elixir` in the Elixir dialect, consistent
with how Elixir source spells the module.

## Amended 2026-07-31: the term depth cap is removed

The **Term depth cap is 10** decision above is reversed.
`MAX_TERM_DEPTH` and the depth argument threaded through `fmt_term`
are gone; `Dialect::term` renders to unbounded depth, and a new
`Dialect::term_limited(term, max_depth)` carries the bounded case for
callers that want it.

Two things were wrong with the original reasoning.

**The cap diverged from OTP.** `Dialect::term`'s counterpart is
`io_lib:format`'s `~p`, which has no depth limit. `~P` and `~W` take a
depth *from the caller* and truncate to `...`; they do not hardcode
one. So a fixed cap of 10 rendered `...` where OTP would have printed
the term, which is silent data loss in a `Display` impl rather than a
safety property. `term_limited` is the `~P` shape, and it is the
right home for a bound.

**A cap was the wrong instrument for the hazard it named.** The
concern -- unbounded stack growth on a deep term -- is real, but the
fix is to not put the input's nesting on the call stack at all.
`fmt_term` is now driven by an explicit frame stack, so unbounded
depth is safe and the cap has nothing left to protect. This matches
what `erly-etf` already did in both directions (`decode.rs` decodes
without recursing into compound children; `Term`'s `Drop` drains
through frames), and it is now the workspace rule --
`docs/stewardship/resilience.md`, "Input depth uses heap worklists too
-- never a depth cap".

The conversion is not free: measured on the `erly-erl-term` sibling
conversion, realistic input is indistinguishable from the recursive
form and structure-dense input costs ~5%. That number is recorded in
`resilience.md` rather than repeated here.

**A note on the precedent this ADR cited.** The value 10 was
justified as "matching the established value in
`erly-crashdump-engine::display::MAX_TERM_DEPTH`". That crate lives in
the companion operator-toolkit repo, as the Context section above says
-- it is not in this workspace, so a reader here cannot check the
claim, and this amendment does not either. That is not a defect in the
original ADR; it is a note that the number's only stated grounding was
unverifiable from this repo, which is worth knowing when a
cross-repo value is cited as a reason.
