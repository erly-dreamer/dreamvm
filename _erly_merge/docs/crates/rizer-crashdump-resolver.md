# rizer-crashdump-resolver

Status: ready
Release: v0.1
Layer: 4 (see xtask layer map; depends on `rizer-symbols` and
`rizer-crashdump`)

## What this crate is

A read-only resolver layer over a `rizer_crashdump::CrashDump<'a>`
that follows `TermValue::HeapPointer(addr)` references through
the dump's heap-state, producing fully-materialised terms in
which every reachable pointer has been chased and replaced with
the value it referred to. Input is an already-parsed crashdump;
output is a `ResolvedTerm` value that distinguishes normal
materialised terms from cycles, dangling addresses, and
depth-cut references using typed markers rather than sentinel
strings.

The forcing function is the toolbox-grade test: any consumer
that wants to *display* terms recovered from a process heap
(cluster explorers, post-mortem TUIs, forensic dump-grep tools,
the existing `rizer-crashdump-inspector`) reaches for "give me
the resolved Erlang term for this address" within the first
hour of work. Without it, consumers see "this term references
heap address `0xDEADBEEF`" but cannot follow the pointer.
Today the only implementation lives embedded inside
`rizer-crashdump-inspector`'s engine; promoting it to a focused
sibling crate gives the next tool builder a reusable primitive
and prevents the implementation from drifting.

What this crate is *not*: it is not a parser, it does not
perform lazy decode of heap sections, and it does not reach
into the dump's text body. It consumes already-decoded
`ProcessHeap` / `LiteralArea` / `BinaryData` values produced by
`rizer-crashdump`'s lazy-decode methods (`parse_proc_heap`,
`parse_literals`, `iter_binaries`, etc.) and walks the typed
result. The format-reader / resolver split mirrors the way OTP
itself separates `crashdump_viewer`'s section-line decoding
from the `expand_proc_heap_dump/2` traversal that materialises
nested terms.

This is a view crate per ADR 0010: structural computation over
already-validated upstream data. It inherits `rizer-crashdump`'s
differential oracle; it does not own one. The bias-risk that
ADR 0008 exists to catch is pinned upstream by the oracle on
heap-entry decode.

Reference: `~/github/erlang/otp/lib/observer/src/crashdump_viewer.erl`
(specifically `expand_proc_heap_dump/2`, `expand_term/3`, and
the heap-pointer-resolution paths in `expand_arg/2`); the
existing `HeapResolver` implementation in the rizer-tools
project's crashdump engine is the starting point but not the
oracle (see *Notes on design choices* below for the divergences).

## Scope

A single crate exposing a `HeapResolver<'cd>` value that borrows
from a parsed `CrashDump<'a>`, plus a typed `ResolvedTerm` enum
for fully-materialised output and a `ResolveOptions` knob for
depth bounding.

### Entry point

```text
/// Which entity owns a heap address. Returned by `HeapResolver::owner_of`.
pub enum OwnerOf<'a> {
    /// A specific process owns this heap entry.
    Process(&'a Pid),
    /// The entry lives in the literal area (shared, no single owner).
    Literal,
    /// The address is not registered in this resolver.
    NotRegistered,
}

pub struct HeapResolver<'cd, 'a> { /* private */ }

impl<'cd, 'a> HeapResolver<'cd, 'a> {
    /// Build the global heap-state map from a crashdump that has
    /// had its term sections materialised (`load_all_terms` or
    /// per-section `parse_*` calls). Heaps still empty at
    /// construction time are simply not in the map; addresses
    /// referencing them resolve to `IncompleteHeap`.
    pub fn new(cd: &'cd CrashDump<'a>) -> Self;

    /// Build with explicit depth / sharing options.
    pub fn with_options(
        cd: &'cd CrashDump<'a>,
        options: ResolveOptions,
    ) -> Self;

    /// Resolve a pointer at a given address. Returns
    /// `ResolvedTerm::IncompleteHeap { addr }` when no entry is
    /// registered at that address; cycles, depth cuts, and
    /// dangling sub-addresses surface as other typed
    /// `ResolvedTerm` variants. Never returns `None`.
    pub fn resolve_at(&self, addr: u64) -> ResolvedTerm;

    /// Resolve a `TermValue` produced by `rizer-crashdump`,
    /// recursively chasing every embedded `HeapPointer`.
    pub fn resolve(&self, term: &TermValue) -> ResolvedTerm;

    /// Look up which entity owns the heap entry at this address.
    /// Returns `OwnerOf::Process` for a process-owned entry,
    /// `OwnerOf::Literal` for the shared literal area, and
    /// `OwnerOf::NotRegistered` when the address is not indexed.
    pub fn owner_of(&self, addr: u64) -> OwnerOf<'_>;

    /// Iterate every (address, owner) the resolver knows about.
    /// Useful for index-building consumers (e.g. "for every heap
    /// address in the dump, what process holds it?").
    pub fn iter_addresses(
        &self,
    ) -> impl Iterator<Item = (u64, Option<&rizer_symbols::Pid>)>;
}
```

### Output shape

```text
/// A term whose `HeapPointer` references have been chased.
///
/// Distinct from `TermValue` so consumers cannot conflate "this
/// is what the parser saw" with "this is what the resolver
/// produced." The variants mirror `TermValue` for
/// already-materialised data; the trailing six variants
/// (`Cycle`, `NonexistingBinary`, `IncompleteHeap`, `Truncated`,
/// `DepthCut`, `IncompleteMap`) are typed markers for the ways a
/// pointer chase can terminate without producing a complete value.
pub enum ResolvedTerm {
    Atom(String),
    SmallInt(i64),
    BigInt(String),
    Float(String),
    Nil,
    Cons(Box<ResolvedTerm>, Box<ResolvedTerm>),
    Tuple(Vec<ResolvedTerm>),
    Map(Vec<(ResolvedTerm, ResolvedTerm)>),
    /// Hash-map trie node (`MapData::HashHead` / `HashNode`).
    /// Consumers wanting flat key/value pairs walk the elements
    /// themselves; faithful trie reconstruction is deferred.
    HashMapNode { elements: Vec<ResolvedTerm> },
    Pid { node: u32, id: u32, serial: u32 },
    Port { node: u64, id: u64 },
    Binary(Vec<u8>),
    /// External-term-format payload decoded via `rizer-etf`,
    /// matching OTP's `binary_to_term/1` call at
    /// `crashdump_viewer.erl` lines 2900-2904.
    ExternalFormat { decoded: rizer_etf::Term },
    /// External-term-format payload that failed to decode
    /// (corrupted dump). Raw bytes preserved for diagnostics.
    MalformedExternalFormat { raw_bytes: Vec<u8>, error: String },
    /// Diagnostic string the dump emitted in place of a term it
    /// could not encode. Carried through verbatim from
    /// `TermValue::InfoString`.
    InfoString(String),
    /// Pointer at `addr` was reached again during this resolve;
    /// the second occurrence is rendered as `Cycle` rather than
    /// looped infinitely. The address is preserved so consumers
    /// can correlate cycles with the heap region they live in.
    Cycle { addr: u64 },
    /// RefcBinary (`Yc` tag) whose backing `=binary:` section was
    /// never registered. OTP renders this as `#CDVNonexistingBinary`
    /// (`parse_heap_term/4` Yc clause, lines 2909-2926). Distinct
    /// from `IncompleteHeap` (Ys deref failure or heap-pointer miss)
    /// and `Truncated` (section registered but slice overruns).
    NonexistingBinary { addr: u64 },
    /// SubBinary (`Ys` tag) deref failure, or any heap-pointer
    /// address not registered in the addr map. OTP renders the Ys
    /// case as `#CDVIncompleteHeap` (`do_deref_ptr/4`, lines
    /// 3105-3115). Distinct from `NonexistingBinary` (Yc-specific).
    IncompleteHeap { addr: u64 },
    /// A binary-bearing entry at `addr` was found, but the cited
    /// slice (`offset..offset+size`) extends past the section's
    /// byte span. Distinct from `NonexistingBinary` /
    /// `IncompleteHeap`: the pointer chase succeeded, only the
    /// bytes promised were not all captured.
    Truncated { addr: u64, offset: u64, size: u64 },
    /// Resolution stopped at the configured maximum depth. The
    /// pointer remains pointed-to but unfollowed; consumers can
    /// re-resolve from `addr` with a deeper budget.
    DepthCut { addr: u64 },
    /// A flat-map's `keys` field resolved to something other than
    /// a tuple. Mirrors OTP's `crashdump_viewer.erl` guard on
    /// `is_tuple(Keys)` (lines 2934-2946): the non-tuple value is
    /// surfaced verbatim rather than fabricating a map entry.
    IncompleteMap {
        keys: Box<ResolvedTerm>,
        values: Vec<ResolvedTerm>,
    },
}

#[derive(Clone, Copy, Debug)]
pub struct ResolveOptions {
    /// Maximum recursion depth before emitting `DepthCut`.
    /// Defaults to 64. The default is chosen to cover deep but
    /// realistic structures (long association lists, nested
    /// tuples) without permitting unbounded recursion on a
    /// pathological dump.
    pub max_depth: usize,
    /// When `true` (the default), an address that has already
    /// produced a fully resolved value during this traversal is
    /// materialised again on a second occurrence (sharing-
    /// preserving behaviour). When `false`, the second
    /// occurrence is folded into `Cycle { addr }` even when no
    /// genuine cycle exists. See *Open questions* on the
    /// sharing-vs-cycle trade-off.
    pub follow_shared: bool,
}

impl Default for ResolveOptions {
    fn default() -> Self {
        Self { max_depth: 64, follow_shared: true }
    }
}
```

### Heap-state model

The resolver indexes three sources at construction:

- Every `(addr, HeapEntry)` pair across every populated
  `ProcessHeap`. Entries are tagged with their owning `Pid`.
- Every `(addr, HeapEntry)` pair from `LiteralArea`. Entries
  here are tagged with `None` (shared, no owner).
- Every `BinaryData` keyed by its address. Refc binaries and
  sub-binaries chase through this map at resolve time.

Addresses are unique across the dump because they are real
machine addresses captured by the emulator. The resolver
therefore does *not* require the consumer to disambiguate by
pid. `owner_of` is a query, not a lookup key. This is a
deliberate departure from a naive "resolve(pid, addr)" shape:
the dump's address space is global, and threading a pid through
the API would force consumers to track it for every nested
pointer chase, which the underlying data does not require.

### Sub-binary resolution

`HeapEntry::SubBinary { ptr, offset, size }` arises from the `Ys`
tag in a crash dump. The resolver handles it by looking up `ptr`
in `binary_map` (the `=binary:` section index, equivalent to OTP's
`lookup_binary_index`). If found, the indicated slice is returned
as `Binary`; if the slice extends past the section's byte span,
`Truncated` is returned. If `ptr` is not in `binary_map`, the
resolver returns `IncompleteHeap { addr: ptr }`.

This matches OTP's `crashdump_viewer.erl::deref_bin` semantics
(lines 3061-3083). In real OTP crash dumps, the `Ys` ptr value is
a tagged BEAM Eterm (`(Eterm)br | br_flags` in `dump_sub_bitstring`,
`erl_process_dump.c` lines 484-488), structurally distinct from both
`=binary:` section addresses (`Binary*`, untagged) and heap-entry
addresses (also untagged). OTP's two lookup paths -- `lookup_binary_index`
and `gb_trees:lookup` -- therefore both fail for any real `Ys` entry,
producing `#CDVIncompleteHeap`. The resolver returns `IncompleteHeap`
for the same reason.

No chain-following through `addr_map` (heap entries): doing so
would diverge from OTP and exercise a shape that cannot appear
in real OTP dumps. Verified: none of the three committed fixtures
(`minimal.dump`, `with-distribution.dump`, `with-many-processes.dump`)
contain a `Ys` entry.

Note on refc-binary resolution: `HeapEntry::RefcBinary { ptr, ... }`
resolves in a single `binary_map` lookup -- the `Yc` ptr is a raw
`Binary*`, which matches the `=binary:` section address directly.

### Cycle and sharing semantics

Cycle detection uses a per-call visited set keyed by address.
The visited set is reset between top-level calls to `resolve` /
`resolve_at` so two adjacent calls on the same resolver are
independent. With `follow_shared = true`, the visited set
unmarks an address after its subtree is materialised
(post-order pop), so a literal that appears twice in a tuple
materialises twice. With `follow_shared = false`, addresses
remain marked, and the second occurrence becomes
`Cycle { addr }`. Default is `true`: dump consumers expect
display fidelity, and the shared-literal case is more common
than genuine cycles. See *Open questions* for the rationale and
revisit triggers.

## Out of scope

### Out of domain

- **Parsing.** The resolver consumes already-decoded
  `ProcessHeap` / `LiteralArea` / `BinaryData` values. Parsing
  is `rizer-crashdump`'s domain, by design.
- **Lazy on-demand parsing of term sections.** Triggering
  `parse_proc_heap` / `parse_literals` is the consumer's
  responsibility. The resolver does not hold a `&mut CrashDump`
  and cannot mutate it; this is the layered shape (a view
  crate does not drive its inputs).
- **Pretty-printing.** No `Display` impl that emits Erlang term
  syntax. Consumers wanting prose render their own (the
  rizer-crashdump-inspector renderer is the case study; it
  belongs there, not here).
- **Term diff.** Comparing two `ResolvedTerm` values is in
  scope of a future `rizer-erl-term-diff` (anticipated; tracks
  alongside the `rizer-etf-diff` thread). Not this crate.
- **Live runtime resolution.** Resolving a term against a live
  node's heap is `rizer-rpc` plus a hypothetical
  `rizer-process-info` adapter -- different protocol, different
  shape. The resolver is file-only.
- **Salsa, async runtimes, logging.** Sans-io per ADR 0002.
- **Crashdump rendering / Display impls.** No `Display` for
  `ResolvedTerm`. Mirrors `rizer-crashdump`'s posture.

### Deferred (with engineering reason)

- **Owned-input resolver.** `HeapResolver<'cd, 'a>` borrows
  from a `CrashDump`. An owned variant for consumers that need
  `'static` (e.g. caching across async boundaries) is
  engineering-bounded: the owned shape requires either a
  `Cow`-style internal model or a clone of every heap entry,
  and the right answer depends on the access pattern of the
  first such consumer. Borrowed-only is the lighter shape;
  ships first.
- **Address-space partitioning across multiple dumps.**
  Resolving a term whose pointer references a *different*
  dump (e.g. cross-node forensic correlation) is in-domain for
  a multi-dump variant but out of scope for v0.1: the
  underlying `CrashDump` borrow is single-dump, and the
  multi-dump shape requires its own `HeapResolverSet` design.
  No consumer needs it yet; the resolver shape is forward-
  compatible (a future `HeapResolverSet` composes per-dump
  resolvers).
- **Fuel / time bound on resolve.** v0.1 caps depth and binary-
  chain length. A wall-clock fuel bound (e.g. "stop after 10ms
  on this single resolve") is engineering-bounded: the
  benchmark needed to set a sensible default does not exist
  yet. Lands when a UI consumer surfaces the need.
- **Criterion benchmark suite.** Per the workspace deferred-
  benchmark pattern. The performance budget above is
  workload-described and the rizer-tools sibling bench
  exercises a comparable workload at a comparable shape.
  *Engineering reason:* a measured budget belongs in this
  crate when the first UI consumer surfaces a render-latency
  regression; adding the bench now risks committing to
  numbers that diverge from the consumer's actual cost
  surface. Lands when a UI consumer surfaces a measured
  budget.
- **Faithful hash-map trie reconstruction.** v0.1 surfaces
  `MapData::HashHead` / `MapData::HashNode` as the typed
  `ResolvedTerm::HashMapNode { elements }` marker -- consumers
  see "this was a hash-map node, here are the resolved
  children" and walk the elements themselves. A reconstruction
  to flat `(key, value)` pairs requires the bitmap-driven trie
  walk in `crashdump_viewer.erl::expand_term/3` (header word
  parse + sub-node descent + leaf k/v extraction), which is
  non-trivial. *Engineering reason:* the toolbox-builder
  primitive consumers reach for first is "tell me what was
  here, in source order"; the flat-pairs reconstruction is a
  display-layer concern best solved when a consumer (likely a
  TUI map-renderer) surfaces a concrete shape requirement.

## Definition of done for v0.1

- `HeapResolver`, `ResolvedTerm`, `ResolveOptions` implemented;
  `new`, `with_options`, `resolve`, `resolve_at`, `owner_of`,
  `iter_addresses` total over their documented inputs.
- `ResolvedTerm::Cycle`, `NonexistingBinary`, `IncompleteHeap`,
  `Truncated`, and `IncompleteMap` each reachable via at least
  one unit test.
- Sub-binary resolution (OTP `deref_bin` semantics): a
  `SubBinary` whose `ptr` matches a `=binary:` section address
  resolves to the sliced bytes (or `Truncated` when the slice
  overruns); a `ptr` not in the `=binary:` index returns
  `IncompleteHeap { addr: ptr }`. No chain-following through
  heap entries -- matches OTP `deref_bin` behaviour.
- RefcBinary resolution: a `RefcBinary` whose `ptr` matches a
  `=binary:` section address resolves to the sliced bytes (or
  `Truncated`); a `ptr` not in the binary index returns
  `NonexistingBinary { addr: ptr }` (OTP's
  `#CDVNonexistingBinary`).
- `ExternalFormat` heap entries decoded via
  `rizer_etf::decode_with_prefix`, matching OTP's
  `binary_to_term/1`. Corrupt bytes surface as
  `MalformedExternalFormat` with raw bytes and error string.
- Real fixtures: tests load the existing `rizer-crashdump`
  fixture corpus (`minimal.dump`, `with-distribution.dump`,
  `with-many-processes.dump`) via
  `rizer_crashdump::CrashDump::from_bytes` plus
  `load_all_terms`, then resolve every `HeapPointer` reachable
  from at least one process's dictionary, message queue, or
  initial-call args. The test asserts:
  - For every reachable pointer, the resolver returns either a
    materialised value or one of the typed markers.
  - The cardinality of `NonexistingBinary` and `IncompleteHeap`
    markers each match a committed expected-count file (so a
    regression that loses track of a pointer source surfaces
    immediately).
- Per-shape unit tests covering the four scenarios named in the
  brief: simple pointer chase to a tuple, cons-list traversal,
  self-referential cycle, unresolved literal-area pointer in a
  dump that did not capture `=literals`, multi-process
  resolution where the same atom is referenced from two
  processes' dictionaries.
- Property test: `follow_shared = true` is reflexive in the
  trivial case (resolving the same address twice in a tuple
  produces equal subtrees); `follow_shared = false` produces
  `Cycle { addr }` on the second occurrence.
- `iter_addresses` returns every address present in the
  fixture corpus' heaps and literal area, with the expected
  owner pid attached for heap entries and `None` for literals.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`. All
  five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and the
  per-crate at-a-glance row in `02-roadmap.md` updated.

## Trust model

Inputs are validated by `rizer-crashdump` upstream. The
resolver inherits that trust posture: malformed dumps cannot
reach this crate (those paths return `CrashDumpError` at
construction time). Resolver-level failure modes are typed and
recoverable: missing Yc binary sections surface as
`ResolvedTerm::NonexistingBinary`; Ys deref failures and
general heap-pointer misses as `ResolvedTerm::IncompleteHeap`;
cycles as `ResolvedTerm::Cycle`; exhausted depth as
`ResolvedTerm::DepthCut`. Corrupt ETF payloads surface as
`ResolvedTerm::MalformedExternalFormat` with the raw bytes
preserved. The resolver never panics on user input.

Same-access caveat applies: a user resolving terms from their
own node's dump.

## Performance budget

- Workload: per-resolve. Two dimensions matter -- the
  construction cost of the global address map (linear in heap
  entries plus literal-area entries) and the per-resolve cost
  (linear in the resolved term's reachable size, with a
  hash-map lookup per pointer).
- Budget: a 10k-entry heap (one large process) builds a
  resolver in under 5ms on a modern machine; resolving a
  fully-connected tuple of 1k entries takes under 1ms once the
  resolver is built. Budget framing borrowed from the existing
  HeapResolver bench in the rizer-tools project's crashdump
  engine, which exercises a comparable workload at a comparable
  shape.
- Benchmarks: deferred at v0.1 per the workspace deferred-
  benchmark pattern. The budget above is workload-described;
  the comparable shape in the rizer-tools project's crashdump
  engine bench serves as a sanity reference. *Engineering reason:* the
  budget number (5ms construction, 1ms resolve) is defensible
  from comparable workloads, but the right measured budget
  comes from the first UI consumer that surfaces a render-
  latency regression. Adding a `criterion` bench now without
  a measured consumer budget would commit to numbers that
  may not match the consumer's actual cost surface. Deferred
  entry (below) carries the trigger.

The resolver is on the UI-display path for crash-triage tools
(cluster explorers rendering a process's mailbox); cold-path
"don't be embarrassing" is *not* the right framing here. A
slow resolver propagates directly into render lag.

## Test strategy

ADR 0010 view-crate inheritance applies: the resolver's logic
is structural computation over already-validated
`rizer-crashdump` data, with no field-extraction defaults, no
arity validation, and no multi-shape dispatch over input
sums. Bias-risk equivalent to a format decoder is absent --
the upstream oracle pins the heap-entry decode, and the
resolver only walks. Concretely:

- **Unit tests.** Per-`ResolvedTerm`-marker tests with
  hand-constructed `OwnedCrashDump`-equivalent fixtures
  (built directly against `rizer-crashdump`'s public types).
  Each of `Cycle`, `NonexistingBinary`, `IncompleteHeap`,
  `DepthCut` reachable.
  Per-shape happy-path tests for each `HeapEntry` variant
  (`Cons`, `Tuple`, `Float`, `BigInt`, `HeapBinary`,
  `RefcBinary`, `SubBinary`, `Map::Flat`, `Map::HashHead`,
  `Map::HashNode`, `ExternalPid`, `ExternalPort`,
  `ExternalFormat`).
- **Real-fixture tests.** Reuse the three committed
  `rizer-crashdump` fixtures. Each test loads the dump,
  materialises every term section via `load_all_terms`,
  builds a `HeapResolver`, walks every reachable pointer
  source, and asserts on a committed
  `resolver_expected.toml` digest (per-fixture: count of
  resolved pointers, count of `NonexistingBinary`, count of
  `IncompleteHeap`, count of `Cycle`, count of `DepthCut`).
  The digest is regenerated
  via a small helper in `cargo xtask gen-resolver-fixtures`
  that runs the resolver against each `rizer-crashdump`
  fixture and writes the counts.
- **No fuzz target.** Input is bounded by the upstream parser
  (which has its own proptest coverage); adding a fuzz target
  here would re-test the same surface.
- **No dedicated differential oracle.** Per ADR 0010, the
  upstream `rizer-crashdump` oracle covers heap-entry decode
  bias. The resolver's correctness is exercised via the
  combined real-fixture + per-marker unit tests named above.

## Runtime stance

Sans-io per ADR 0002. Pure data + traversal. The borrowed
`HeapResolver<'cd, 'a>` shape mirrors `CrashDump<'a>`'s
zero-copy posture; consumers wanting an owned variant clone
individual `ResolvedTerm` results. Std-only plus
`rizer-symbols` and `rizer-crashdump`. No `unsafe`, no panics
on user input.

Serde is opt-in via the `serde` feature per ADR 0014 and
pulls in matching features on `rizer-symbols` and
`rizer-crashdump`. `ResolvedTerm` is the natural
serialize target (consumers shipping resolved snapshots over
the wire); `HeapResolver` itself is *not* serialised (it
holds borrows; serialising the inputs is the consumer's
choice via `rizer-crashdump`'s own serde feature).

## Open questions

1. **Sharing vs cycles default.** Default `follow_shared =
   true` means a literal referenced twice in a tuple
   materialises twice, which preserves display fidelity but
   doubles the rendered size for shared structure. The
   alternative default (`false`) keeps the rendered tree
   compact but renders shared values as `Cycle { addr }`,
   which is a typed marker the consumer must understand.
   Sharing-preserving wins for v0.1 because the inspector's
   existing renderer assumes it, and the most common
   "shared" case is a heap pointer to an atom literal that a
   user expects to see rendered, not flagged. Revisit if a
   consumer surfaces a heap with deeply shared structure
   where doubling causes pain.
2. **Depth-cut budget.** Default `max_depth = 64` is
   judgement: deep enough for realistic association lists and
   tuple trees, shallow enough that an accidental cycle
   surfaces quickly. The pre-existing inspector uses 20,
   which is too aggressive (real heaps have nested supervisor
   state deeper than that). Revisit if real-fixture tests
   hit the cap on legitimate data.
3. **`InfoString` propagation.** The dump emits `S<text>` for
   terms it could not encode (e.g. funs the emulator could
   not introspect). The resolver carries it through verbatim
   as `ResolvedTerm::InfoString`. Consumers may want to
   distinguish "this is a dump-emitted info string" from
   "this is a resolver-emitted depth cut" -- the typed
   variants do that today. If a consumer surfaces a need to
   collapse them (e.g. for unified rendering), a small helper
   on `ResolvedTerm` is the right shape, not a new variant.
4. **Source-address breadcrumbs.** Should `ResolvedTerm`
   carry the source heap address for each materialised
   subtree, so consumers can highlight regions in a TUI?
   The current shape does not; addresses appear only on the
   marker variants (`Cycle`, `NonexistingBinary`,
   `IncompleteHeap`, `DepthCut`).
   Adding a `WithAddr(u64, Box<ResolvedTerm>)` wrapper or a
   parallel `Vec<u64>` index has a cost (every term doubles
   in size); v0.1 ships without it. Revisit when a TUI
   consumer surfaces a concrete need to highlight source
   regions.
5. **Persistent-term resolution.** Persistent terms have
   their own section (`=persistent_terms`), with `(key,
   value)` pairs that may themselves contain `HeapPointer`
   values into the literal area. v0.1 treats them as
   ordinary `TermValue` inputs to `resolve` -- the consumer
   feeds each `PersistentTermEntry::key` /
   `PersistentTermEntry::value` through `resolve` directly.
   No special-case API for persistent terms; revisit if the
   common-case shape is verbose.
6. **Multi-OTP-version pointer encoding.** v0.1 targets the
   same OTP range as `rizer-crashdump` (OTP 26+). If older
   OTP versions emit slightly different `H<hex>` shapes that
   `rizer-crashdump` accepts, the resolver inherits whatever
   the parser produces. No version-aware logic here.

## Notes on design choices

Five load-bearing decisions worth calling out:

- **Distinct `ResolvedTerm` enum, not "`TermValue` with
  pointers chased."** The pre-existing
  `rizer-crashdump-inspector` resolver reuses `TermValue` and
  encodes resolution failures as either a left-over
  `HeapPointer` (for unresolved / cycle cases) or
  `TermValue::InfoString("...")` (for depth cuts). This
  conflates three distinct situations with three distinct
  consumer responses, and abuses `InfoString` -- which has a
  documented meaning at the parser layer (the dump's `S...`
  diagnostic emission). A typed enum forces consumers to
  handle each case explicitly and preserves
  `InfoString`'s parser-layer meaning.
- **Global address map keyed by `u64`, not pid-keyed maps.**
  Heap addresses in a crashdump are real machine addresses;
  they are unique across all process heaps and the literal
  area by construction. A pid-keyed map would force consumers
  to thread a pid through every nested resolve call, which
  the underlying data does not require. `owner_of(addr)` is a
  query, not a lookup key. This matches how OTP's own
  `crashdump_viewer` walks heap pointers -- it has no notion
  of "which process owns this address" at the traversal
  layer; ownership is recovered as a separate step.
- **Per-call visited set, not resolver-lifetime visited set.**
  Cycle detection scope is one top-level `resolve` /
  `resolve_at` call. Two adjacent calls on the same resolver
  do not share state; a literal seen by call A is not "off
  limits" for call B. The pre-existing inspector resolver
  shares the visited set across the whole nested traversal,
  which causes a known bug: a heap pointer that legitimately
  appears twice in a tuple resolves correctly the first time
  and renders as a raw `HeapPointer` the second time. The
  scope-doc design fixes this by popping the visited set
  post-order under `follow_shared = true`.
- **Borrowed `HeapResolver<'cd, 'a>`, not owned.** Crashdumps
  can be multi-GB; the in-memory `CrashDump<'a>` already
  threads borrows from the source bytes. The resolver
  borrowing from it keeps the toolbox-shape consistent. An
  owned variant earns its place when a consumer needs
  `'static` (the usual async-cache pattern); it does not
  earn its place speculatively.
- **No `address_to_pid` HashMap as a separate field.** The
  inspector resolver stores `(HeapEntry, Option<Pid>)` per
  address. The clean shape is the same -- the entry and its
  owner share an entry in the address map, and `owner_of` is
  a single lookup. The pre-existing implementation also
  clones `HeapEntry` into the map; the planned implementation
  borrows from `&'cd CrashDump<'a>`, eliminating the clone
  cost (which dominates construction on large heaps).

## References

- Pre-existing implementation: the `HeapResolver` in the
  rizer-tools project's crashdump engine. Starting point for the
  public-API shape; not an oracle. Three known divergences
  captured above (visited-set scope, depth-cut sentinel,
  `TermValue` reuse).
- Upstream types:
  `crates/rizer-crashdump/src/types.rs` (`ProcessHeap`,
  `HeapEntry`, `TermValue`, `MapData`, `LiteralArea`,
  `BinaryData`).
- OTP-side reference:
  `~/github/erlang/otp/lib/observer/src/crashdump_viewer.erl`,
  specifically `expand_proc_heap_dump/2`, `expand_term/3`,
  `expand_arg/2`. The traversal pattern there is the
  spiritual ancestor of the resolver's walk.
- Format documentation:
  `~/github/erlang/otp/erts/emulator/beam/erl_process_dump.c`
  (the encoder source for `H<addr>` and the heap-entry
  payload formats; load-bearing for understanding what the
  resolver consumes).
