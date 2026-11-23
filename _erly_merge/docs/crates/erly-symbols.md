# erly-symbols

Status: ready
Release: v0.1
Layer: 1 (see xtask layer map)

## What this crate is

The single foundation crate for cross-cutting BEAM identity types.
Atoms, module references, pids, ports, references, and node names
are defined once here and flow through every other crate without
conversion noise. Per ADR 0004 this is the load-bearing decision
that protects the toolbox feel; per ADR 0001 it sits at layer 1
with `std`-only dependencies.

## Scope

Identity types and their construction / conversion helpers:

- **`Atom`** -- a 24-byte Erlang atom (on 64-bit targets) with inline
  small-string storage (`<= 22` UTF-8 bytes), zero-copy `'static`
  literal storage (`Atom::from_static`), and shared `Arc<str>` storage
  for longer dynamic names (`23..=255` characters). Content-based
  equality, ordering, and hashing across all three representations;
  implements `Deref<Target = str>`, `AsRef<str>`, `AsRef<[u8]>`, and
  `Borrow<str>`. Fallible construction paths, all returning
  `Result<Atom, AtomError>`:
  - `Atom::from_utf8(&[u8])` validates bytes claimed as UTF-8
    (`ATOM_UTF8_EXT` / `SMALL_ATOM_UTF8_EXT`, tags 118 / 119).
    Invalid UTF-8 is a typed error.
  - `Atom::from_latin1(&[u8])` accepts deprecated latin-1 bytes
    (`ATOM_EXT` / `SMALL_ATOM_EXT`, tags 100 / 115) and decodes
    them losslessly into UTF-8 at construction. Cannot fail on
    encoding (every byte in `0..=255` is a valid latin-1
    codepoint), but can fail on length cap.
  - `impl FromStr for Atom`, `TryFrom<&str>`, and `TryFrom<String>`
    cover Rust string call sites (`"foo".parse::<Atom>()`,
    `Atom::try_from(s)`).
  - All fallible constructors enforce a length cap of 255 *characters*
    per OTP (not bytes; UTF-8 makes those non-equal). Construction
    returns `AtomError::TooLong` past the cap.
  - `Atom::from_static(&'static str) -> Atom` is a `const fn`
    allocation-free constructor for compile-time literals; panics at
    compile time (or runtime) if the literal exceeds 255 characters.
  - `Atom::known(&str) -> Atom` is the infallible convenience for
    statically-known atom literals (`"ok"`, `"reply"`, `"badrpc"`
    and similar short keyword atoms). Panics past the cap; the
    contract is "the caller has pre-validated the length." Used
    pervasively across BIF-wrapper codec crates to keep the call
    sites compact; for user-supplied or wire-decoded input the
    fallible constructors above remain the right call.
- **`ModuleRef`** -- a cross-language module reference. Enum keyed
  by source language, carrying enough to reconstruct the canonical
  BEAM atom form on demand. Conversion rules per OTP semantics
  and the respective language compilers' atom-emission contracts:
  - Erlang: `foo` <-> `Atom("foo")`. No transformation; the source
    name is the BEAM atom verbatim.
  - Elixir: `["Foo", "Bar"]` <-> `Atom("Elixir.Foo.Bar")`. The
    Elixir compiler prefixes every module atom with the literal
    `"Elixir."`; we keep that prefix as a canonical part rather
    than implicitly stripping it, so `ModuleRef::Elixir` parts
    always start with `"Elixir"`. Bare-alias inputs (`Foo.Bar`)
    normalise to the prefixed form on construction.
  - Gleam: `["mod", "sub"]` <-> `Atom("mod@sub")`. Gleam's
    compiler emits nested module names joined by `@` (a character
    illegal in unquoted Erlang atoms, used precisely so the
    encoding is unambiguous). Single-segment Gleam modules
    (`gleam_stdlib`) round-trip but contain no `@`, so the
    atom -> parts decode is fallible and returns `None` for them;
    callers that already know the language keep the bare name.
- **`Pid`** -- canonical OTP-26 `NEW_PID_EXT` shape (tag 88).
  Fields private; construct via `Pid::new(node: Atom, id: u32,
  serial: u32, creation: u32) -> Self`. All creation values
  including 0 are accepted (ADR 0012). Accessors: `node() -> &Atom`,
  `id() -> u32`, `serial() -> u32`, `creation() -> u32`. Producer
  crates widen narrower legacy encodings (`PID_EXT` tag 103) before
  constructing; this crate carries only the canonical form.
  Crash-dump constructor: `Pid::from_crashdump_text(text: &str,
  local_node: Atom) -> Option<Self>` parses `<NodeIndex.Id.Serial>`
  text from `erl_crash.dump` files; discards the node-index slot,
  uses the caller-supplied `local_node` atom, and sets `creation = 1`
  (the erly-crashdump convention; see Notes section).
- **`Port`** -- canonical OTP-26 `V4_PORT_EXT` shape (tag 120).
  Fields private; construct via `Port::new(node: Atom, id: u64,
  creation: u32) -> Self`. All creation values including 0 are
  accepted (ADR 0012). Accessors: `node()`, `id() -> u64`,
  `creation() -> u32`. Narrower encodings (`NEW_PORT_EXT` tag 89)
  widen at the producer.
- **`Ref`** -- canonical OTP-26 `NEWER_REFERENCE_EXT` shape
  (tag 90) under `DFLAG_V4_NC`. Fields private; construct via
  `Ref::new(node: Atom, creation: u32, ids: &[u32]) -> Result<Self,
  ConstructionError>`. `ids` length must be `1..=REF_MAX_IDS` (5);
  all creation values including 0 are accepted (ADR 0012). The
  supplied `ids.len()` is preserved exactly; trailing zero words are
  NOT stripped. This is load-bearing for OTP alias-pid-refs: OTP's
  `erts_pid_ref_lookup` rejects refs whose word count differs from
  `ERTS_PID_REF_NUMBERS`. Encoded shape is distinct from value identity:
  `Ref::new(n, c, &[1, 2])` and
  `Ref::new(n, c, &[1, 2, 0, 0, 0])` retain different word counts but
  compare equal, hash equally, and have equal ordering, matching OTP's
  trailing-zero normalization.
  Accessors: `node()`, `creation() -> u32`, `ids() -> &[u32]`
  (returns the encoded words verbatim). The fixed-size internal
  array keeps the type allocation-free.
- **`NodeName`** -- a validated `name@host` atom. Stored as an
  `Atom` plus the byte position of the `@` so name and host are
  zero-copy slices. Construct from text via
  `NodeName::parse(input: &str) -> Result<Self, NodeNameError>`, or
  retain an already-decoded atom without allocating via
  `NodeName::from_atom(atom: Atom) -> Result<Self, NodeNameError>`.
  Validation: exactly one `@`, non-empty `name` and `host`, no ASCII
  whitespace anywhere.
  Host is permissive: IPv6 literals (`name@[::1]`) and IDN-style
  hostnames are accepted; structural host parsing is out of scope.
  Accessors: `name() -> &str`, `host() -> &str`, `as_str() -> &str`,
  `as_atom() -> &Atom`.
  Consuming conversion `Atom::from(node_name)` recovers the canonical
  atom without validation, allocation, or reference-count churn.
  Implements `Borrow<str>`, so maps keyed by `NodeName` can be
  queried with a canonical node atom's `&str` without parsing or
  allocating another `NodeName`.
  `NodeNameError` variants: `BadAtCount`, `EmptyName`, `EmptyHost`,
  `Whitespace`, `TooLong`.
- **`FunctionRef`** -- an `M:F/A` triple naming an
  Erlang/Elixir/Gleam function. Fields private; construct via
  `FunctionRef::new(module: ModuleRef, name: Atom, arity: u8)`.
  Accessors: `module() -> &ModuleRef`, `name() -> &Atom`,
  `arity() -> u8`. Derives `Debug + Clone + PartialEq + Eq + Hash
  + PartialOrd + Ord`; `Display` renders the canonical OTP MFA
  form `module:name/arity`, including Erlang atom quoting, streaming
  the module through `ModuleRef::write_erlang_atom_form` so no
  intermediate `Atom` is built. `arity` is `u8` to match OTP's
  documented bound (`erlang:fun_info/2`'s `arity` field, 255 max).
- **`MonitorTarget`** -- the canonical target of a monitor operation:
  `Pid(Pid)` for a direct process, `Name(Atom)` for a registered name.
  Used by both wire-protocol callers (`erly-erldist`: `MONITOR_P`,
  `DEMONITOR_P`, `MONITOR_P_EXIT` control messages) and static-dump
  callers (`erly-crashdump`: `Link list` monitor entries). Note:
  `erly-cluster`'s `MonitorInfo` extends this shape with a `node`
  identity in its `Name` variant for the live-introspection case; that
  extension is a legitimate divergence that lives in `erly-cluster`.
  Derives `Debug + Clone + PartialEq + Eq + Hash + PartialOrd + Ord`.
- **`TypeRef`** -- an `M:T/A` triple naming an Erlang `-type`,
  `-opaque`, or `-nominal` declaration. Fields private; construct
  via `TypeRef::new(module: ModuleRef, name: Atom, arity: u8)`.
  Accessors and derives match `FunctionRef`. Distinct type from
  `FunctionRef` even though the surface is identical: functions
  and types share neither namespace nor lookup semantics in OTP
  (no two-table collision risk; the type system prevents
  cross-namespace lookups). Source-form rendering of type
  references (`module:name(Arg1, Arg2)`) is the pretty-printer's
  job in `erly-spec`; this layer carries the identity form.
- **`Mfa`** -- a `{Module, Function, Arity}` identity triple with
  public fields (`pub module: Atom`, `pub function: Atom`,
  `pub arity: u32`; arity is `u32` for parser permissiveness --
  OTP's enforced bound is 255 but text-log producers can emit
  larger values). Derives `Debug + Clone + PartialEq + Eq + Hash +
  PartialOrd + Ord`. `Display` renders as `module:function/arity`
  with Erlang-convention atom quoting. With the `serde` feature,
  derives `Serialize` / `Deserialize` directly: the structural
  shape is the only invariant, so any `(Atom, Atom, u32)` triple
  is valid. Per ADR 0019: consolidates `FprofMfa`, `EprofMfa`,
  `CprofMfa`, and the arity-only half of `erly-trace-events::Mfa`.

Public surface beyond the types: `Atom::as_str`, `Atom::as_bytes`,
the typed `AtomError`, `NodeNameError`, `ConstructionError`
(shared by `Pid`, `Port`, `Ref`), and display-parse errors
`PidParseError`, `PortParseError`, `RefParseError`, and
`MfaParseError` (all deriving `Debug + Clone + PartialEq + Eq`), the
four module conversion helpers (`elixir_module_to_erlang_atom`,
`erlang_atom_to_elixir_module`, `gleam_module_to_erlang_atom`,
`erlang_atom_to_gleam_module`),
`ModuleRef::write_erlang_atom_form<W: fmt::Write>(&self, out: &mut W)
-> fmt::Result` (the streaming counterpart to `ModuleRef::to_atom`,
writing the BEAM atom in Erlang source form without allocating and
without the 255-character cap, since a formatter is not building an
atom),
`REF_MAX_IDS`, and `Display` / `Debug` impls for all types.

The atom-quoting predicate and source-form printer also live here
per ADR 0004:

- `is_bare_atom_name(name: &str) -> bool` -- true if `name` can be
  rendered as a bare (unquoted) atom in Erlang source. Mirrors
  `erl_scan`'s rules: lowercase ASCII first character, ASCII
  alphanumerics / `_` / `@` continuation, not a reserved keyword.
- `is_reserved_word(name: &str) -> bool` -- the OTP-canonical
  twenty-nine-keyword set per `erl_scan.erl::reserved_word/1`.
- `push_atom_name(out: &mut String, name: &str)` -- canonical
  source-form printer: bare if safe, otherwise single-quoted with
  the standard named-control, octal, and hexadecimal escape
  sequences. Used by `erly-erl-ast`, `erly-erl-term`, `erly-spec`,
  and `erly-appup` (consolidated from per-crate copies that had
  drifted).
- `write_atom_name<W: Write>(out: &mut W, name: &str) -> fmt::Result`
  -- the `fmt::Write`-generic variant of `push_atom_name`, for callers
  that write to a `Formatter` rather than a `String`.
- `write_joined_atom_name<W, S>(out: &mut W, parts: &[S], separator: char)
  -> fmt::Result` -- applies the same canonical quoting rules to a segmented
  atom name while streaming the joined parts without an intermediate
  allocation.
- `parse_atom_name(input: &str) -> Option<(Cow<'_, str>, &str)>` -- parse
  a quoted or bare atom from source text, returning the decoded name and
  the remaining input. Inverse of `push_atom_name`. The name borrows from
  `input` for the bare form and is owned for the quoted form, where escape
  sequences have to be decoded into a fresh buffer.

OTP versions targeted: OTP 23+, matching the dist-version-6 stance
of `erly-erldist` (see `02-roadmap.md` phase 3).

## Out of scope

### Out of domain

- **ETF encode / decode of these types.** `erly-etf` owns the
  byte <-> term mapping, including widening legacy forms (`PID_EXT`,
  `NEW_PORT_EXT`, `NEW_REFERENCE_EXT`, `ATOM_EXT`,
  `SMALL_ATOM_EXT`) to the canonical wire shapes carried here. This
  crate is the identity layer; encoding is a higher-layer concern.
- **Distribution atom-cache references.** `ATOM_CACHE_REF`
  (tag 82) requires connection state; it lives in `erly-erldist`
  and is dereferenced before an `Atom` reaches here. Construction
  helpers in `erly-symbols` accept only resolved bytes. Different
  layer, different concern.
- **Source-language identities other than `FunctionRef` and
  `TypeRef`** (record names, variable names, behaviour names).
  Those live with the source crate that produces them, keyed on
  `Atom` where they need cross-crate equality. Function and type
  references earn their place here because known callers
  (`erly-spec`, and higher-layer signature-diff tools) exist,
  satisfying ADR 0004's identity-once trigger. Other source-language
  names remain out of domain unless and until the same identity-once
  trigger fires for them.
- **File ids and source-position types.** These are analysis and
  source-crate concerns, not runtime identity types. A tool builder
  reaching for `erly-symbols` to carry BEAM identity types would not
  expect source positions here; those belong with the crates that
  produce and consume them (e.g. `erly-erl-ast`). Out of domain.
- **Logging, async, or any I/O.** Sans-io per ADR 0002 in spirit.
  This crate is pure data; no runtime, no logging, no async surface.
  Logging and I/O are application-layer concerns.
- **Provenance metadata on identity types** (originating BEAM,
  originating node, lifecycle). When provenance varies, it lives
  in a side-table on the consuming crate keyed on the shared
  identity. ADR 0004 spells this out. Caller-side concern; not
  part of the identity layer.
- **Salsa wiring.** Foundation types here are plain
  `Send + Sync + 'static` data; salsa integration is a different
  layer. Per ADR 0003 that lives in a `erly-symbols-salsa` adapter
  crate, which is a focused crate with clear shape and purpose --
  it ships when its scope is nailed down, not on caller demand.

### Deferred (with engineering reason)

No current deferrals. All in-domain, no-blocker items are either
implemented or classified as out-of-domain above.

## Definition of done for v0.1

- All identity types (`Atom`, `ModuleRef`, `Pid`, `Port`, `Ref`,
  `NodeName`, `FunctionRef`, `TypeRef`, `MonitorTarget`, `Mfa`) and
  their error types (`AtomError`, `NodeNameError`, `ConstructionError`)
  implemented with the surface described above.
- All four module conversion helpers implemented and verified
  against a committed oracle generated from the language's own
  toolchain -- the Elixir oracle for `elixir_module_to_erlang_atom`
  and `erlang_atom_to_elixir_module`, the Gleam oracle for
  `gleam_module_to_erlang_atom` and
  `erlang_atom_to_gleam_module`. Edge cases landed: Elixir bare-alias
  normalisation, double-prefix treated as valid unusual module
  (`Elixir.Elixir.Foo`), Gleam single-segment fallible decode, Gleam
  multi-segment round-trip, atoms without language markers classified
  as Erlang. `ModuleRef::Elixir` parts invariant (always start with
  `"Elixir"`) enforced through the `ModuleRef::elixir(parts)` smart
  constructor; the variant cannot be constructed with a missing prefix
  through the public API. The two encode fns
  (`elixir_module_to_erlang_atom`, `gleam_module_to_erlang_atom`) return
  `Result<Atom, AtomError>` to surface length-cap violations explicitly
  rather than panicking; the two decode fns return
  `Option<Vec<&str>>`, borrowing the segments from the supplied
  `&Atom` rather than allocating an owned `String` per segment.
- Round-trip property tests pass for: latin-1 -> Atom -> latin-1
  encode; UTF-8 -> Atom -> UTF-8 by identity; ModuleRef across
  Erlang / Elixir / Gleam encode-decode; `Pid` / `Port` / `Ref`
  constructor -> accessor round-trip (field values survive the
  `new()`/accessor cycle); `Ref` length preservation
  (`ids.len()` is preserved exactly for re-encoding, while `[1, 2]`
  and `[1, 2, 0, 0, 0]` have the same value identity. OTP rejects
  pid-refs whose `len != ERTS_PID_REF_NUMBERS`, so encoded arity
  remains significant);
  `NodeName` `parse` -> `name()`/`host()`/`as_str()` round-trip.
  ETF byte-level round-trip (encoding `Pid`/`Port`/`Ref` and
  decoding via `binary_to_term/1`) belongs in `erly-etf`.
- Real-fixture test interns every atom from a committed real-BEAM
  atom table and verifies count and content.
- Hash + clone benchmark for `Atom` lands as a Criterion target;
  result documented inline in this scope doc once item 3 closes.
- The `Pid` / `Port` / `Ref` construction discipline open question
  is resolved: fields are private, constructors enforce invariants
  (`Ref::ids` length `1..=5`), typed errors via `ConstructionError`.
  `Pid::new` and `Port::new` return `Self` (total; ADR 0012 relaxed
  the creation==0 rejection). `Ref::new` still returns `Result`
  because `ids` length can fail. `Ref` preserves the input `ids`
  length exactly; trailing zero words are NOT stripped. Equality,
  hashing, and ordering compare the full fixed-size `ids` array
  directly via manual `PartialEq`, `Hash`, and `Ord` impls. Because
  `ids[len..]` is always zero, two refs that differ only in encoded
  word count share the same internal array, so full-array comparison
  is equivalent to OTP's trailing-zero normalization without an
  explicit normalization pass. `PartialOrd` and `Ord` compare node
  then creation, then reference words from highest index to lowest as
  OTP does. Equal refs therefore remain interchangeable as `HashMap`
  and `BTreeMap` keys even when their encoded word counts differ.
- Layer 1 entry in `crates/xtask/src/main.rs::layer_map`. `cargo build`,
  `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, `cargo fmt --check --all`, and
  `cargo xtask check-layers` all green.
- Public API has no `unsafe`, no panics on user input (`panic!`
  reserved for invariant violations per stewardship), no `unwrap`
  in non-test code.
- `FunctionRef` and `TypeRef` derive `Ord` (callers like
  `erly-spec` use them as `BTreeMap` keys for deterministic
  iteration); `ModuleRef` and `ModuleParts` derive `PartialOrd +
  Ord` to support that. Lexicographic ordering: variant order,
  then component-wise (atom or parts vector). Unit tests verify
  ordering stability and `BTreeMap` / `BTreeSet` membership.
- `Pid` implements `PartialOrd + Ord` using OTP term order: serial,
  id, node atom, then node creation. `Port` likewise follows OTP:
  node atom, node creation, then id. This preserves deterministic
  `BTreeSet` iteration without diverging from BEAM ordering.
- `ModuleRef` variant construction bypasses are closed: `Elixir` and `Gleam`
  variants wrap their parts in `ModuleParts`, a public struct with a private
  constructor, so direct variant construction from outside the crate is
  impossible at the type level. `ModuleRef::parts()` accessor exposes the
  parts slice for pattern-matching callers.
- `ModuleRef::from_atom(&Atom) -> Self` convenience constructor: three-way
  classification into `Elixir` (prefix `"Elixir."` or bare `"Elixir"`),
  `Gleam` (contains `@`), or `Erlang` (everything else). Eliminates
  manual parts-slice conversion at call sites.
- `erlang_atom_to_elixir_module` handles the bare `"Elixir"` atom, returning
  `Some(["Elixir"])`. Closes the `ModuleRef::elixir(&[])` -> `to_atom()` ->
  decode round-trip gap.
- `ModuleRef::to_atom()` `TooLong` path covered by unit tests (long Elixir
  module and long Gleam path exceeding the 255-character cap).
  `ModuleRef::write_erlang_atom_form` has no such path -- printing a name
  is not constructing an atom -- and `FunctionRef` / `TypeRef` `Display`
  render an over-cap module in full rather than as a placeholder. Unit
  tests cover both the over-cap render and the equivalence of the
  streaming form with `write_atom_name(out, to_atom()?.as_str())` across
  every `ModuleRef` variant.
- `NodeName` multi-byte (non-ASCII) parsing verified by unit tests: latin-
  extended name part, CJK host, and both-parts-multibyte roundtrip. Confirms
  byte-position tracking is correct across variable-width UTF-8 sequences.
- `Ref` all-zero `ids` path covered by unit tests: `Ref::new(node, 1, &[0])`
  stores `len=1, ids=[0,0,0,0,0]` and `ids()` returns `&[0]` verbatim.
  A 3-element all-zero slice similarly returns `&[0, 0, 0]`. The two refs
  preserve different encoded lengths but compare equal under OTP value
  identity.
- `Pid`, `Port`, and `Ref` `Display` documented honestly as
  erly-specific debug-friendly formats (not OTP shell output):
  each places the node atom where OTP places the numeric node
  channel number (the atom-table index of the node name, 0 for
  the local node). `Ref::Display` additionally prints its id
  words in encoded (`Ref::ids`) order where OTP's printer walks
  them from the highest index down. `NodeName::parse`
  permissive-validation rationale documented in the struct-level
  doc comment.
- `Atom::from_latin1` doc comment records the no-inverse design decision:
  the wire-format re-encoding inverse is `erly-etf`'s responsibility.

## Performance budget

- Workload: hot in every caller. Atom equality in chunk readers
  and identity comparisons; atom hashing for `HashMap` keys; atom
  cloning when threading through APIs.
- Budget:
  - Clone is `O(1)` (`Arc<str>` clone is one atomic increment),
    bounded at a few nanoseconds.
  - Equality and hashing are content-based, `O(atom-length)`. The
    OTP 255-character cap bounds atom length to ~1 KB worst case;
    typical atoms (`gen_server`, `behaviour_info`) are 5-30 bytes
    and complete in tens of nanoseconds.
  - UTF-8 construction is validation cost plus one allocation for
    the `Arc<str>`. Inputs of 255 bytes or fewer skip a separate
    codepoint-count walk because their byte length already proves the
    character cap; longer multibyte inputs still count codepoints.
    Latin-1 ASCII input uses that path directly, while non-ASCII
    input transcodes through a bounded stack buffer before the same
    single `Arc<str>` allocation. Construction remains bounded in
    the sub-microsecond range.
- `ModuleRef` / `Pid` / `Port` / `Ref` / `NodeName` clone is also
  `O(1)`: each contains an `Atom` (which is `Arc<str>`) plus
  fixed-size scalars or another `Arc<str>`.
- `NodeName::parse` finds its separator and validates whitespace in
  one byte pass. Inputs no longer than 255 bytes need no separate
  codepoint walk; longer UTF-8 inputs stop as soon as a 256th
  codepoint proves the atom cap was exceeded.
  `NodeName::from_atom` performs the same structural validation while
  retaining the atom's `Arc<str>` allocation; conversion into `Atom`
  moves that allocation into an owned term without cloning.
- Measured numbers (rustc 1.92.0, OTP 28, x86_64 Linux, 2026-05-07):

  | Operation          | short (10 B) | medium (50 B) | long (250 B) |
  | ------------------ | ------------ | ------------- | ------------ |
  | clone              | 11.58 ns     | 11.58 ns      | 8.01 ns      |
  | hash               |  6.47 ns     | 10.60 ns      | 35.17 ns     |
  | eq (equal)         |  1.22 ns     |  1.44 ns      |  2.44 ns     |
  | eq (diff len)      |  0.44 ns     |  --           |  --          |
  | eq (same len/diff) |  --          |  1.42 ns      |  --          |

  Clone is dominated by the atomic increment and cache-line effects,
  not content length, consistent with `Arc<str>` semantics.
  Equality benefits from slice length short-circuit; hashing scales
  linearly with byte count as expected.
- Construction measurements (rustc 1.94.0, x86_64 Linux, 2026-07-29):

  | Constructor | ASCII 10 B | ASCII 250 B | Multibyte 255 chars |
  | ----------- | ---------- | ----------- | ------------------- |
  | `from_utf8` | 16.12 ns   | 18.50 ns    | 169.60 ns           |
  | `FromStr`   | 14.97 ns   | 16.55 ns    | 23.97 ns            |

  The byte-length fast path improved the measured ASCII cases by
  7-24% versus the unconditional codepoint walk. The long multibyte
  cases, which still require the walk, changed by at most 1.5%.
- Benchmarks: Criterion target in `benches/atom.rs`. Re-run when
  the construction or comparison path changes.
- Hash / clone / eq of `ModuleRef` / `NodeName` / `Pid` / `Port` /
  `Ref` derive from their constituent `Atom`s; the atom benchmark is
  the load-bearing measurement and these types add only fixed-size
  scalar overhead. Adding per-type benches would not catch a
  regression that the atom bench misses. No separate Criterion targets
  are needed for these types.
- Future opt-in interning: if a profiled workload (likely the
  deferred analyzer pipeline) shows atom comparison as a
  bottleneck, a `erly-symbols-intern` adapter crate or an
  opt-in `Atom::intern()` upgrade path can layer hash-cons on
  top of the same public type. That adapter crate ships when its
  scope is nailed down, not on caller demand.

## Test strategy

- **Real fixtures.** A handful of compiled BEAMs covering the
  three target languages, including at least one cross-language
  cluster (an Erlang module that calls a Gleam module so the atom
  table contains both naming conventions). Bytes committed
  verbatim under `crates/erly-symbols/tests/fixtures/`. Until
  the workspace `erly-fixtures` regeneration tool lands per the
  test-infrastructure note in `02-roadmap.md`, fixtures may be
  borrowed from any other source of real BEAM artefacts and
  committed as bytes here.
  - `tests/atom_realfixture.rs` (2 tests): interns every atom from
    a committed real BEAM atom table; anchors that the full corpus
    of real-world atoms loads without error.
- **Property tests.** `proptest` targets:
  - `tests/atom_props.rs` (11 tests, 5 proptest! blocks): latin-1
    round-trip, UTF-8 round-trip, `NodeName` well-formed / malformed
    rejection; the file carrying the four property-test axes
    described below.
  - `tests/identity_props.rs`: `Pid`, `Port`, `Ref`, `NodeName`,
    `FunctionRef`, `TypeRef`, `MonitorTarget` constructor-accessor
    round-trips; `Ref` Display+FromStr round-trip; `Ref`
    encoded-word preservation and OTP-29-source-locked trailing-zero
    value identity; `Ref` ids-length invariants; `Ord` stability;
    `HashSet`/`BTreeSet` membership.
  - `tests/module_ref_props.rs` (20 tests, 9 proptest! blocks):
    `ModuleRef` encode/decode round-trip across Erlang / Elixir /
    Gleam; edge cases including bare `Elixir`, double-prefix,
    long-Elixir / long-Gleam `TooLong` paths.
- **Differential / oracle tests.** Two committed oracles:
  - `crates/erly-symbols/tests/fixtures/atom_oracle.toml` captures
    OTP 28's behaviour for `binary_to_atom/2` on a curated set of
    boundary and edge-case inputs. Generated by `cargo xtask gen-atom-oracle`
    (see ADR 0008) and asserted in `tests/atom_oracle.rs`.
  - `crates/erly-symbols/tests/fixtures/elixir_module_oracle.toml`
    captures Elixir's `Module.concat/1` + `Atom.to_string/1`
    output for curated Elixir module names (bare-alias, prefixed,
    double-prefix, stdlib names). Generated by
    `mise exec -- cargo xtask gen-elixir-module-oracle` and
    asserted in `tests/elixir_module_oracle.rs`. Regenerate
    deliberately when the Elixir version in `mise.toml` changes;
    the file diff is the audit trail.
  - `tests/fixtures/identity_order_oracle.toml` captures OTP PID
    and port comparisons whose fields conflict under ordinary Rust
    struct ordering. `cargo xtask gen-identity-order-oracle`
    constructs external identity terms from ETF bytes under the
    pinned OTP and records their standard-order results.
  - `tests/fixtures/gleam_module_oracle.toml` captures what the
    Gleam compiler emits for a set of curated module names.
    `mise exec -- cargo xtask gen-gleam-module-oracle` writes a
    dependency-free Gleam project with one module per input plus
    an aggregator that calls into all of them, runs `gleam build`
    (for `.cache` and OTP compilation) and
    `gleam compile-package --target erlang --no-beam` (for textual
    `.erl` emission), and reads four answers out of what the
    compiler wrote: the `-module` attribute, the stem it wrote the
    `.erl` under, how a remote call in another module spells the
    module, and the stem of the module's `.cache`. Asserted in
    `tests/gleam_module_oracle.rs`, which pins
    `gleam_module_to_erlang_atom`, `ModuleRef::to_atom`,
    `erlang_atom_to_gleam_module`, `ModuleRef::from_atom`, and
    `ModuleRef::write_erlang_atom_form` against those columns.
    Regenerate deliberately when the `gleam` version in
    `mise.toml` changes; the file diff is the audit trail.

    The first three columns are not independent witnesses of the
    rule. Gleam mangles a module name in one function,
    `module_erlang_name` (`compiler-core/src/build.rs:431`), and
    the `-module` attribute, the `.erl` stem and the remote call
    all call it, so their pairwise agreement is true by
    construction; what they carry separately is whether the result
    was escaped and what it was written into. `cache_stem` is the
    one column Gleam derives elsewhere -- `CacheFiles::new`
    (`compiler-core/src/build/package_loader.rs:1814-1815`) has its
    own inline `replace("/", "@")` -- so it is the only pair whose
    disagreement would mean the rule had forked inside Gleam.

    The oracle is generated from the shipped compiler binary
    rather than from a `gleam-core` dev-dependency (the pattern
    `erly-gleam-cache` uses). There the fixture genuinely cannot
    catch what the differential can: a positional `bitcode`
    encoding drifts by field order without changing the byte
    count, so a committed fixture agrees with a wrong mirror.
    Here the mangling rule is a total function of the segment
    list, so a committed fixture is a complete witness of it for
    the segment shapes in the corpus; and the only coverage
    `gleam-core` would add is over `escape_atom_string` applied to
    a module name -- a path Gleam cannot actually reach, because a
    module whose name needs escaping does not compile (see the
    upstream-issues entry below). That is not worth the whole
    compiler in the dev-dependency graph of the workspace's
    most-depended-on crate. The decision rests on those two legs
    alone: an earlier version of this paragraph also claimed the
    fixture witnessed the rule at three independent emission
    sites, which was not true -- see the column note above.

    Corpus limit, not a gap we chose: a single-segment Gleam
    module named after an Erlang reserved word (`div`, `after`,
    `receive`) cannot be in the corpus, because Gleam emits
    `-module(div).` unescaped and erlc rejects it. erly's own
    rendering is correct for that shape (`'div'`), and it is
    covered by the inline `atom_quoting` tests. Recorded in
    `docs/upstream-issues.md` and `docs/upstream-footguns.md`.
- **Additional integration test files:**
  - `tests/gleam_module_oracle.rs` (3 tests): encode, decode, and
    Erlang-source-form assertions against the committed
    Gleam-module oracle described above.
  - `tests/monitor_target.rs` (7 tests): `MonitorTarget` variant
    construction, equality, and accessor correctness.
  - `tests/serde_roundtrip.rs` (11 tests): `Atom`, `NodeName`,
    `Pid`, `Port`, `Ref`, `MonitorTarget`, `Mfa` serde feature
    round-trips, plus a pinned-shape assertion on `Ref`'s emitted
    JSON (requires `features = ["serde"]`).
- **Inline tests in source files** (91 tests total):
  `src/atom_quoting.rs` (33), `src/function_ref.rs` (13),
  `src/mfa.rs` (18), `src/type_ref.rs` (10), `src/node_name.rs` (4),
  `src/atom.rs` (3), `src/pid.rs` (5), `src/port.rs` (5).
- **Fuzz targets.** Not in v0.1. Atom construction is finite
  (length-capped, single decode rule); ModuleRef conversions are
  pure string manipulation. Revisit if a real caller surfaces
  a parser shape that warrants fuzzing.

## Runtime stance

Sans-io. Pure data + parsers. `Send + Sync + 'static`. No salsa,
no tokio, no async-std, no logging dependency.

Serde is opt-in via the `serde` feature per ADR 0014. The feature
is off by default. `Atom` and `NodeName` deserialize via their
validating constructors (`Atom::from_str`, `NodeName::parse`) so
the OTP 255-character cap and `name@host` form are honoured on
deserialize. `Pid`, `Port`, `MonitorTarget`, and `Mfa` deserialize
directly because their only invariant is structural (any combination
of fields is valid per ADR 0012). `Ref` deserializes through a private
`RefRepr` shape so the `1..=REF_MAX_IDS` invariant on `ids` is
enforced.

`Atom`, `NodeName`, and `Ref` implement `Serialize` by hand rather
than through `serde(into = ...)`. The `into` form has to produce an
owned value first -- a `String` copy of a name the type already holds
contiguously, or a `Vec<u32>` copy of the id words -- for every value
serialized. The hand-written impls borrow instead and emit the same
shape; `ref_serializes_the_shape_it_deserializes` pins that shape so
the hand-written `Serialize` and the derived `Deserialize` cannot
drift.

## Open questions

1. **Language-aware Pid / Port / Ref display formatting.** The
   default `Display` for `Pid` writes `<node.id.serial>` with
   the node atom included; the OTP shell shows local pids as
   `<0.id.serial>` and Elixir's iex shows `#PID<0.id.serial.0>`.
   Operators expect their language's format. Today callers
   that need this carry their own dialect logic
   (`erly-crashdump-inspector`'s engine has a `Dialect` trait
   doing exactly this, duplicated across every pid-printing
   tool). Options when a second caller surfaces:
   (a) per-dialect format methods on each identity type
   (`pid.format_erlang()`, `pid.format_elixir()`); (b) a
   `Dialect` enum + `format` method; (c) a separate
   `erly-symbols-display` adapter crate per ADR 0014 (heavier,
   but matches the adapter pattern when serialization opinions
   pile up). No commitment yet; the foundation crate stays
   neutral. Tracked upstream in the companion toolkit's crashdump wishlist.
2. **Pid construction from crash-dump text.** Resolved:
   `Pid::from_crashdump_text(text, local_node)` added. Parses
   `<NodeIndex.Id.Serial>` from crash-dump text; discards the
   node-index slot; sets `creation = 1`. Rationale for
   `creation = 1` (not 0): crash dumps record post-restart
   pids; using 1 keeps crashdump-origin pids distinguishable
   from live local-encoding pids (OTP emits `creation = 0` on
   its `DFLAG_LOCAL_EXT`/`DFLAG_ETS_COMPRESSED` fast path).
   The convention is now documented in code rather than as
   tribal knowledge inside `erly-crashdump`'s pid_port module.
   ADR 0012 permits any creation value. Original question
   tracked as SYM-002 in the companion toolkit's wishlist.

## Notes on design choices

Three load-bearing decisions, surfaced briefly because the
alternatives are tempting:

- **One `Atom` type, not one per source language.** Splitting
  atoms by language forces every cross-language caller to
  convert at boundaries. The BEAM shares an atom table across
  languages by design; the crate reflects that. Language flavour
  lives on `ModuleRef`, which names a producer; `Atom` carries
  only the canonical bytes.
- **`Arc<str>` backing, no global interner.** A foundation crate
  should not impose process-global mutable state on its
  callers. `Arc<str>` is `Send + Sync + 'static`, cheap to
  clone, and content-equal across construction paths, which
  is what every realistic caller in phases 1-9 needs. Hash-
  consing is a future opt-in if a profiled workload (likely the
  deferred analyzer pipeline) demands sub-nanosecond equality.
- **`NodeName` permissive host validation.** The `host` portion is
  validated only for non-empty and no ASCII whitespace. IPv6
  literals (`name@[::1]`) and IDN punycode hostnames
  (`node@xn--example.com`) are accepted. Structural host parsing
  (RFC 952, RFC 5952) is out of scope: OTP's distribution protocol
  carries node names as atoms with no structural constraint on the
  host beyond "it was a valid atom."
- **`Ref` encoded shape and value identity.** `Ref::new` preserves input
  length exactly; trailing zero words are not stripped from `ids()`.
  This preserves alias-pid-ref classification
  (`ERTS_PID_REF_NUMBERS = 5` on 64-bit), because
  `erts_pid_ref_lookup` rejects refs whose word count does not match.
  Equality, hashing, and ordering compare the full fixed-size `ids`
  array directly. Because `ids[len..]` is always zero, this is
  equivalent to comparing the trailing-zero-normalized words, matching
  OTP exact equality and term order. Consequently `&[1, 2]` and
  `&[1, 2, 0, 0, 0]` re-encode differently but represent the same
  Erlang value.
- **Canonical OTP-26 wide forms for `Pid` / `Port` / `Ref`.**
  Once an identity reaches this crate it is in canonical shape;
  callers never branch on encoding age.
