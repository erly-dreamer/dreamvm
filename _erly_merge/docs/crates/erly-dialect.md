# erly-dialect

Status: ready
Release: v0.1
Layer: 3 (see xtask layer map; depends on `erly-symbols` and `erly-etf`)

## What this crate is

The consolidated language-dialect rendering crate for the erly toolbox.
Every tool that surfaces BEAM identifiers to a user must choose a rendering
convention -- should a pid appear as `<0.42.0>` (Erlang shell) or
`#PID<0.42.0>` (Elixir iex)? -- and without a shared home for that decision
each tool invents its own `Dialect` trait, accumulating drift across method
names, `local_node` plumbing, and term-truncation depth policy.

`erly-dialect` is the crate that carries the rendering opinion so foundation
types (`erly-symbols`, `erly-etf`) stay neutral. The analogy is ADR 0003's
salsa adapter crates: the foundation carries plain types; the opinion lives in
a separate crate. ADR 0021.

The forcing function is observable: `erly-crashdump-engine` (in the companion
operator-toolkit) already defines a local `trait Dialect` with `ErlangDialect`
and `ElixirDialect` impls; `erly-trace-blocking`, `erly-fprof`, `erly-eprof`,
and `erly-cprof` each face the same need the moment they produce user-visible
output. `erly-dialect` is where they converge.

## Scope

- **`Dialect` enum** with three variants: `Erlang`, `Elixir`, `Gleam`.
  `Copy` (dialect is plumbed through config structs without ownership cost).
  Derives `Debug + Clone + Copy + PartialEq + Eq + Hash + PartialOrd + Ord`.
  Optional `serde` feature per ADR 0014 (off by default); derives
  `Serialize + Deserialize` with `rename_all = "lowercase"` so the wire form
  matches `Display` and `FromStr`.
- **`FromStr`** -- case-insensitive parse of `"erlang"`, `"elixir"`, `"gleam"`.
  Returns `UnknownDialect` error on unrecognised input.
- **`Display`** -- lowercase variant name. `Dialect::Erlang` -> `"erlang"`.
  Round-trips with `FromStr`.
- **Formatter methods on `Dialect`**, each returning a public wrapper type
  that implements `fmt::Display` and holds borrows (no heap allocation):

  ```rust
  impl Dialect {
      pub fn atom<'a>(&self, atom: &'a Atom) -> AtomDisplay<'a>;
      pub fn module<'a>(&self, module: &'a ModuleRef) -> ModuleDisplay<'a>;
      pub fn function<'a>(&self, func: &'a FunctionRef) -> FunctionDisplay<'a>;
      pub fn mfa<'a>(&self, mfa: &'a Mfa) -> MfaDisplay<'a>;
      pub fn pid<'a>(&self, pid: &'a Pid, local_node: Option<&'a NodeName>)
          -> PidDisplay<'a>;
      pub fn port<'a>(&self, port: &'a Port, local_node: Option<&'a NodeName>)
          -> PortDisplay<'a>;
      pub fn reference<'a>(&self, r: &'a Ref, local_node: Option<&'a NodeName>)
          -> RefDisplay<'a>;
      pub fn term<'a>(&self, term: &'a Term) -> TermDisplay<'a>;
      pub fn term_limited<'a>(&self, term: &'a Term, max_depth: usize)
          -> TermDisplay<'a>;
  }
  ```

  Wrapper types (`AtomDisplay`, `ModuleDisplay`, `FunctionDisplay`,
  `MfaDisplay`, `PidDisplay`, `PortDisplay`, `RefDisplay`, `TermDisplay`) are
  public so callers can store them in struct fields or `Vec`s without
  re-calling the method.

- **`local_node` is per-call** -- not stored on `Dialect`. Tools that format
  identifiers from multiple nodes in the same output pass the correct local
  node at each call site. A single-node tool trivially wraps the call.

- **Nesting depth is the caller's to choose.** `Dialect::term` renders a
  term in full, however deep it goes -- the counterpart of OTP's `~p`, which
  has no cap either. `Dialect::term_limited` takes the bound as an argument,
  the way OTP's `~P` / `~W` do, and renders sub-terms at depth >= the bound
  as `...`. Both run over an explicit heap frame stack, so an unlimited
  render (or a bound no term reaches) is safe at any depth. A hardcoded
  ten-level cap used to be baked into `Dialect::term`, silently truncating
  ordinary terms with no way to ask for more; see
  `docs/stewardship/resilience.md`.

- **`UnknownDialect`** -- the error type returned by `FromStr`.

### Re-exports

The crate re-exports the following types at the top level so callers
do not need a separate dep to name the identity types they are formatting:

```text
pub use erly_etf::Term;
pub use erly_symbols::{Atom, FunctionRef, Mfa, ModuleRef, NodeName, Pid, Port, Ref};
```

These are additive conveniences; the canonical definitions remain in
`erly-etf` and `erly-symbols`.

### Cross-dialect rendering matrix

| Value | Erlang dialect | Elixir dialect | Gleam dialect |
|-------|----------------|----------------|---------------|
| Erlang atom `foo` | `foo` | `:foo` | `foo` |
| Erlang atom `'Foo'` | `'Foo'` | `:'Foo'` | `'Foo'` |
| Atom `nil` | `nil` | `nil` (bare, no colon) | `nil` |
| Atom `true` | `true` | `true` (bare, no colon) | `true` |
| Atom `false` | `false` | `false` (bare, no colon) | `false` |
| Elixir module `Elixir.Foo.Bar` | `'Elixir.Foo.Bar'` | `Foo.Bar` | `'Elixir.Foo.Bar'` |
| Gleam module `mod@sub` | `mod@sub` | `:mod@sub` | `mod/sub` |
| Erlang module `lists` | `lists` | `:lists` | `lists` |
| Elixir module `Elixir.Foo.Bar` (as FunctionRef) | `'Elixir.Foo.Bar':f/1` | `Foo.Bar.f/1` | `'Elixir.Foo.Bar':f/1` |
| Gleam module `mod@sub` (as FunctionRef) | `mod@sub:f/1` | `:mod@sub.f/1` | `mod/sub.f/1` |
| Erlang module MFA (`lists:reverse/1`) | `lists:reverse/1` | `:lists.reverse/1` | `lists:reverse/1` |
| Elixir module MFA (`Elixir.Foo.Bar:baz/0`) | `'Elixir.Foo.Bar':baz/0` | `Foo.Bar.baz/0` | `'Elixir.Foo.Bar':baz/0` |
| Gleam module MFA (`mod@sub:init/1`) | `mod@sub:init/1` | `:mod@sub.init/1` | `mod/sub.init/1` |
| Local pid (`nonode@nohost` or node matches) | `<0.42.0>` | `#PID<0.42.0>` | `<0.42.0>` |
| Remote pid | `<node.42.0>` | `#PID<node.42.0>` | `<node.42.0>` |
| Port | `#Port<node.id>` | `#Port<node.id>` | `#Port<node.id>` |
| Reference | `#Ref<node.id0.id1>` | `#Reference<node.id0.id1>` | `#Ref<node.id0.id1>` |
| Map | `#{k => v}` | `%{k => v}` | `#{k => v}` |
| List | `[a, b]` | `[a, b]` | `[a, b]` |
| Tuple | `{a, b}` | `{a, b}` | `{a, b}` |
| Binary (UTF-8 printable, <=32 bytes) | `<<"hello">>` | `<<"hello">>` | `<<"hello">>` |
| Binary (non-UTF-8 or non-printable, <=32 bytes) | `<<1, 2, 3>>` | `<<1, 2, 3>>` | `<<1, 2, 3>>` |
| Binary (UTF-8 printable, >32 bytes) | `<<"...">>` (string form) | `<<"...">>` (string form) | `<<"...">>` (string form) |
| Binary (UTF-8 non-printable, >32 bytes) | `<<...>> (N bytes)` | `<<...>> (N bytes)` | `<<...>> (N bytes)` |
| Binary (non-UTF-8, >32 bytes) | `<<...>> (N bytes)` | `<<...>> (N bytes)` | `<<...>> (N bytes)` |
| BitBinary | `<<N bits>>` | `<<N bits>>` | `<<N bits>>` |
| Float (e.g. 1.5) | `1.5` (Rust `{:?}`) | `1.5` | `1.5` |
| SmallInteger / Integer | `42` | `42` | `42` |
| BigInt (<=16 bytes) | decimal | decimal | decimal |
| BigInt (>16 bytes) | decimal (arbitrary-precision) | decimal | decimal |
| Nil | `[]` | `[]` | `[]` |
| Export (`fun M:F/A`) | `fun m:f/0` | `fun m:f/0` | `fun m:f/0` |
| NewFun (`#Fun<M.old_index.old_uniq>`) | `#Fun<m.3.7>` | `#Fun<m.3.7>` | `#Fun<m.3.7>` |
| AtomCacheRef | `<<atom_cache_ref:N>>` | `<<atom_cache_ref:N>>` | `<<atom_cache_ref:N>>` |
| NativeRecord | `records:create(m, n, [{f, v}], #{is_exported => true})` | `records:create(:m, :n, [{:f, v}], #{is_exported => true})` | `records:create(m, n, [{f, v}], #{is_exported => true})` |

Notes:

- **Atom quoting** uses `erly_symbols::push_atom_name` in all dialects for
  the bare-or-quoted decision. Elixir atoms prepend `:` to the quoted form.
  `mod@sub` is a valid bare atom (lowercase first, `@` is a valid
  continuation character per `erl_scan` rules) so it displays as `:mod@sub`
  in Elixir, not `:'mod@sub'`.
- **Elixir MFA separator** is `.` (dot), not `:` (colon). Erlang and Gleam
  non-Gleam-module MFAs use `:`. Gleam-module MFAs in the Gleam dialect use
  `.` with the slash-joined module name (`mod/sub.f/1`). This applies to both
  `dialect.function(&FunctionRef)` and `dialect.mfa(&Mfa)`.
- **Erlang-dialect rendering uses `push_atom_name` quoting consistently across
  all formatter methods**, matching the OTP shell's behaviour. Elixir module
  atoms (e.g. `Elixir.Foo.Bar`) start with uppercase and therefore get
  single-quoted: `'Elixir.Foo.Bar':baz/0`. Both `dialect.function(&FunctionRef)`
  and `dialect.mfa(&Mfa)` produce byte-equal output for equivalent inputs;
  `Mfa::Display` is also byte-equal to `dialect.mfa` in Erlang dialect.
- **Mfa module classification** borrows the module atom text at format time.
  `Mfa` carries only an `Atom` for the module field; the dialect formatter
  classifies it on the fly (Erlang / Elixir / Gleam) to apply the appropriate
  per-dialect rendering without constructing module parts.
- **Atom and module rendering streams into `fmt::Formatter`.** Canonical atom
  quoting, joined BEAM module atoms, function names, and MFA components do not
  allocate intermediate strings or module-part vectors.
- **Gleam primitive fallbacks** (Pid, Port, Ref, atom, list, tuple, map) are
  Erlang-form at v0.1. No widely-established Gleam runtime shell convention
  exists. The deferred entry below covers the revisit trigger.
- **`Elixir` bare module** (`ModuleRef::elixir(&[])` normalises to `["Elixir"]`)
  displays as `Elixir` in Elixir dialect, consistent with how Elixir source
  spells the module.
- **BigInt decimal rendering.** Values with up to 16 bytes are accumulated into
  a `u128` and rendered with Rust's built-in decimal formatter. Values wider
  than 16 bytes use the workspace `num-bigint` policy. Its radix conversion
  batches work into machine-word chunks and switches to larger divisors for
  very large values; decimal digits then write directly into the supplied
  formatter. Both paths produce the same output as the OTP shell
  (`io:format("~w", [N])`). The previous hex fallback (`0x...`) for large
  integers is removed; tool output now matches OTP shell output for all
  integer sizes.
- **NativeRecord rendering is a diagnostic shape**, not parseable source. All
  three dialects emit `records:create(Module, Name, [{Field, Value}, ...],
  #{is_exported => Bool})`. The wrapper text (`records:create`, the option-map
  open `#{`, the literal `true`/`false`) is fixed Erlang-shaped; the nested
  atoms and field values render dialect-aware (e.g. `:foo` in Elixir, `foo` in
  Erlang and Gleam). NativeRecord is an OTP 29 wire-level shape; tools that
  want canonical source-form text for a native record should reconstruct it
  from the module's record definition, not from this rendering.
- **Binary rendering** has a size and printability split. Binaries up to 32
  bytes that are valid UTF-8 with only printable / `\n` / `\t` content render
  as `<<"...">>` (string form, with `"` and `\` escaped); all other up-to-32-
  byte binaries render as a byte list `<<b1, b2, b3>>`. For binaries larger
  than 32 bytes the byte-list form is dropped: printable UTF-8 still renders
  as `<<"...">>` so long readable strings stay readable, while non-printable
  UTF-8 and non-UTF-8 collapse to `<<...>> (N bytes)` to keep diagnostic
  output bounded. All three dialects share this behaviour at v0.1.
- **Float rendering uses Rust `{:?}`**, which matches OTP for most values
  (e.g. `1.5`) but diverges for some edge cases (e.g. OTP prints `1.0e10`
  while Rust `{:?}` prints `10000000000.0`). This is an intentional v0.1
  choice -- switching to `ryu` or Grisu3 introduces a dep and a behaviour
  change that needs its own scope. Documented here as an intentional
  divergence so tool builders are aware.

## Out of scope

### Out of domain

- **Language-aware `Display` on foundation types directly.** Foundation types
  (`Pid`, `Port`, `Ref`, `FunctionRef`) stay neutral per ADR 0003's precedent.
  A `Pid` is a `Pid`; its `Display` is the erly-debug format. Callers
  wanting dialect-aware rendering depend on `erly-dialect`. This crate is not
  the place to annotate `Pid` with language opinions.
- **A fourth dialect without an ADR.** The enum is closed. A new dialect
  requires an ADR to justify it, an implementation with test coverage, and a
  scope-doc update. Dialects are facts about languages; they are not user-
  extensible hooks. See ADR 0021.
- **Async or runtime dependencies.** Pure `Display` impls; no I/O, no tokio,
  no async-std. The crate is sans-io in spirit even though it does not decode
  wire bytes.
- **Salsa wiring.** Dialect is `Copy`; it does not benefit from incremental
  computation. A salsa adapter crate is not anticipated.
- **Serializer-specific formatters** (JSON, TOML, MessagePack field naming).
  Those are application-layer concerns owned by the tools that produce those
  formats. This crate renders to `Display` strings only.
- **Runtime-policy logic** (e.g. "choose dialect based on connected node's
  OTP version"). Application-layer concern; callers pass a `Dialect` to the
  formatter.

### Deferred (with engineering reason)

- **Gleam primitive rendering specialisation** (Pid, Port, Ref, atom, map,
  list, tuple). Gleam has no widely-established runtime shell convention
  for these types at time of writing. *Engineering reason:* the blocker
  is the absence of a Gleam convention to render against, not the
  absence of a caller. If Gleam establishes primitive-rendering
  conventions (via a REPL, a debugger, or a tooling standard), the
  `Gleam` variant is amended and the rendering matrix updated. v0.1
  ships Erlang-form fallbacks for Gleam primitives rather than returning
  `None` / an error, which would impose an unnecessary match on all
  callers.
- **Differential oracle** (`cargo xtask gen-dialect-oracle`). The Erlang and
  Elixir dialects' pid and MFA renderings can be oracle-tested against OTP-
  shell output and `iex inspect/1` respectively, following ADR 0008 /
  ADR 0021. *Engineering reason:* the xtask subcommand + probe escript for
  dialect output are not yet authored. The hand-curated test cases against
  known OTP shell and iex output are the v0.1 test discipline; the oracle
  is a test-discipline enhancement (automated regression coverage against
  live OTP output), not a coverage gap in the rendering spec.

## Definition of done for v0.1

- `Dialect` enum with `Erlang`, `Elixir`, `Gleam` variants. Derives per
  spec. `FromStr` (case-insensitive), `Display` (lowercase). `UnknownDialect`
  error type.
- Nine formatter methods (`atom`, `module`, `function`, `mfa`, `pid`, `port`,
  `reference`, `term`, `term_limited`) returning public wrapper types. All
  wrapper types implement `Display`.
- Term rendering is unbounded by default and bounded on request, over a heap
  frame stack rather than the native call stack.
- Optional `serde` feature per ADR 0014. `Dialect` round-trips through
  serde_json as a lowercase string.
- Cross-dialect rendering matrix implemented as specified. Atom quoting
  uses `erly_symbols::push_atom_name`. Elixir MFA uses `.` separator.
  Gleam module uses `/` join. Gleam primitives use Erlang-form fallbacks.
- Test suite: `erlang_render.rs`, `elixir_render.rs`, `gleam_render.rs`
  (hand-curated against known OTP/iex/Gleam conventions), `depth_cap.rs`,
  `from_str.rs`, `serde_roundtrip.rs` (under `#[cfg(feature = "serde")]`).
- Workspace member added; layer-3 entry in xtask layer map. `cargo xtask
  check-layers` passes.
- `#![forbid(unsafe_code)]`. `cargo clippy --all-targets --features serde
  -D warnings -D missing_docs` passes clean. `just gate` passes.
- Scope doc `docs/crates/erly-dialect.md` written per ADR 0005.
- At-a-glance table in `docs/design/02-roadmap.md` updated.

## Performance budget

- Workload: display formatting in tool output paths (crash dump rendering,
  trace output, cluster inspection). Not a hot inner loop; called at human-
  output rate.
- Budget: constant-factor formatter cost per identifier. Allocations are
  bounded and transient: wrapper types hold borrows (no cloning of identity
  types), and module paths write their parts directly into the output
  formatter when quoting is unnecessary. BEAM-atom quoting still uses one
  capacity-sized joined string plus atom-quoting scratch. Large-BigInt decimal
  conversion allocates the arbitrary-precision value and its output digit
  vector, but does not construct an intermediate decimal `String`. Export
  terms stream both canonically quoted atom names directly into the formatter.
  Printable binary contents and their Erlang string escapes also stream
  directly into the formatter without an intermediate escaped string.
  The `Display` target's own buffer is always externally supplied. "Don't be
  embarrassing" is the v0.1 bar per ADR 0015.
- Benchmarks: deferred per ADR 0015; trigger is a hot-path profile from a
  caller workload. No benchmark authoring required before v0.1 ships.

## Test strategy

- **Hand-curated unit tests.** Six integration test files in
  `crates/erly-dialect/tests/`, each covering one axis:
  `erlang_render.rs`, `elixir_render.rs`, `gleam_render.rs` (all three
  dialects' rendering rules with explicit expected strings), `depth_cap.rs`
  (unbounded rendering and caller-supplied truncation), `from_str.rs`
  (round-trip through
  `FromStr` + `Display`), `serde_roundtrip.rs` (serde feature).
- **No differential oracle at v0.1.** Hand-curated tests are cross-checked
  against known OTP shell output and iex conventions. Oracle deferred;
  see Out of scope above.
- **No real fixtures required.** Rendering is pure computation over typed
  values; no committed BEAM bytes or ETF captures needed.

## Runtime stance

Sans-io in spirit. Pure `Display` implementations over typed values.
`Send + Sync + 'static` (wrapper types hold shared borrows; the wrapped
values are `Send + Sync`). No tokio, no async-std, no logging.

Serde opt-in via the `serde` feature per ADR 0014. The feature enables serde
on `erly-symbols` and `erly-etf` transitively. `Dialect` direct-derives
`Serialize + Deserialize` with `rename_all = "lowercase"` -- its only
invariant is the three-variant closed set, which serde enforces via unknown-
variant rejection.
