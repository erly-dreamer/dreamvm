# dreamvm-loader

Status: ready
Milestone: v0.1; v0.4 (G2-main on_load repr restore)
Layer: 4 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The `.beam` file reader for DREAM. Accepts a path to a `.beam` file,
drives `erly-beam-format` to parse the IFF container and decode its
structural chunks (atom table, export/import/local tables, literal
table, optional line table), then drives `erly-beam-disasm` to decode
the raw `Code` chunk bytes into a typed `Disassembly`. The result is
a `ModuleRepr` -- DREAM's in-memory module shape -- ready for
`dreamvm-ir` to lower into the fixed-size DREAM IR. Also owns a
`ModuleRegistry` that maps module-name atoms to their loaded
`ModuleRepr`, covering the access pattern the interpreter needs
(`lookup by atom -> reference to instructions`). The crate has no
I/O interface of its own beyond accepting a path or a byte slice;
once the bytes are read the rest is pure transformation.

## Scope

- **`pub struct ModuleRepr`** -- the in-memory module representation
  produced by `load_beam`. Fields:
  - `name: erly_symbols::Atom` -- module name (atom-table index 1)
  - `functions: Vec<erly_beam_disasm::Function>` -- decoded function
    bodies in code order; each carries name, arity, entry label, and
    instruction list
  - `atoms: Vec<erly_symbols::Atom>` -- the full atom table, 0-based
    (wire indices are 1-based; wire index `i` maps to `atoms[i - 1]`,
    so use `atom_at` rather than indexing the vec with a raw wire index)
  - `exports: Vec<erly_beam_format::Export>` -- name/arity/label triples
  - `imports: Vec<erly_beam_format::Import>` -- module/name/arity triples
  - `locals: Vec<erly_beam_format::Local>` -- local function table
    (empty vec when `LocT` chunk absent)
  - `literals: Vec<erly_etf::Term>` -- literal table entries from
    `LitT`; empty vec when absent
  - `line_table: Option<erly_beam_format::LineTable>` -- source line
    info; `None` when the module has no `Line` chunk (e.g. compiled
    `+slim`)
  - `attributes: Option<erly_etf::Term>` -- module attributes from
    `Attr`; `None` when stripped
  - `compile_info: Option<erly_etf::Term>` -- compile-time proplist
    from the `CInf` chunk (source, options, version, time); `None`
    when stripped. Carries the raw ETF `Term`; consumed by
    `erlang:get_module_info(M, compile)`
  - `md5: [u8; 16]` -- module identity digest per `beam_lib:md5/1`
- **`pub fn load_beam(path: impl AsRef<Path>) -> Result<ModuleRepr, LoaderError>`**
  -- the filesystem entry point. Performs one synchronous
  `std::fs::read` then delegates to `parse_beam`. Sans-io beyond the
  single read.
- **`pub fn parse_beam(bytes: &[u8]) -> Result<ModuleRepr, LoaderError>`**
  -- the core entry point; `load_beam` calls this. Accepts bytes
  already in memory (test fixtures, pre-loaded modules, network-
  fetched code). All chunk decoding happens here; the sans-io shape
  keeps the decoding logic testable without filesystem round trips.
- **`pub enum LoaderError`** -- structured error type (`thiserror`-based):
  - `Io(std::io::Error)` -- file read failure
  - `BeamFormat(erly_beam_format::BeamError)` -- IFF / chunk decode
    failure
  - `Disasm(erly_beam_disasm::DisasmError)` -- bytecode decode failure
- **`pub fn atom_at(&self, wire_idx: u32) -> Option<&Atom>`** (on
  `ModuleRepr`) -- returns the atom at the given 1-based wire index
  (the index used in `.beam` bytecode operands), or `None` if out of
  range. Wire index 0 is reserved by BEAM; `atom_at(0)` returns
  `None`. Bridges the 1-based-wire / 0-based-vec gap that is
  otherwise a footgun for IR-lowering code.
- **`pub struct ModuleRegistry`** -- in-memory module store:
  - `pub fn new() -> Self`
  - `pub fn register(&mut self, module: ModuleRepr) -> Option<ModuleRepr>` --
    returns the previous `ModuleRepr` for that name on a replace,
    `None` on a fresh insert. The caller sees the displaced entry so
    hot-reload callers can manage old-code lifetime without a
    separate lookup.
  - `pub fn lookup(&self, name: &erly_symbols::Atom) -> Option<&ModuleRepr>`
  - `pub fn len(&self) -> usize`
  - `pub fn is_empty(&self) -> bool`
  - `pub fn iter(&self) -> impl Iterator<Item = (&Atom, &ModuleRepr)>` --
    yields pairs in deterministic lexicographic order (BTreeMap).
    Useful for diagnostics, inspect subcommands, and module-table
    dumps in `dreamvm-interp`.
- **Chunks parsed**: `AtU8` / `Atom` (atom table), `ExpT`
  (exports), `ImpT` (imports), `LocT` (locals), `Code` (bytecode via
  disasm), `LitT` (literals), `Line` (source locations), `Attr`
  (module attributes), `CInf` (compile info, surfaced as
  `ModuleRepr::compile_info` since v0.5 Phase 3). `StrT` (string
  table) is enforced as a mandatory chunk by `ParsedBeam::parse` but
  not surfaced as a `ModuleRepr` field; its bytes contribute to the
  MD5 digest. The MD5 identity digest covers the standard significant-
  chunk set per `ParsedBeam::module_md5`, matching OTP's
  `beam_lib:md5_chunks/0` (`Atom`, `AtU8`, `Code`, `StrT`, `ImpT`,
  `ExpT`, `FunT`, `LitT`, `Meta`, `Recs`, `DbgB`).

- **`records: Vec<RawRecordDef>`** -- native-record definitions from the OTP 29
  `"Recs"` chunk (empty for the vast majority of modules). The chunk is a
  three-`u32` header (version, record count, field count) followed by one
  beam-encoded `call_last/3` instruction per record:
  `{Name, IsExported, [FieldAtom, Default | Absent, ...]}`. `records.rs` carries
  a minimal self-contained compact-term operand reader for exactly the tags the
  chunk uses (`a` atom, `i` inline int, `z=4` literal, `z=1` list; a `u`-tag `0`
  is the Absent/mandatory-field marker) -- it does NOT reuse
  `erly-beam-disasm`'s `pub(crate)` decoder. Defaults are surfaced as raw
  `erly_etf::Term`; `dreamvm-ir` converts them and registers per-`DreamModule`.

## Out of scope

### Out of domain

- **Bytecode interpretation.** `dreamvm-loader` produces `ModuleRepr`;
  executing the instructions is `dreamvm-interp`'s job. Clean
  separation prevents circular deps between the loader and runtime.
- **IR lowering.** `ModuleRepr` exposes `erly_beam_disasm::Instruction`
  values verbatim. Lowering to DREAM's fixed-size IR lives in
  `dreamvm-ir` (layer 6), which consumes `ModuleRepr` as input.
- **`.app` file parsing.** Application resource files are Erlang-term
  format (ETF); parsing and loading them is `dreamvm-code-server`'s
  responsibility at v0.3+. Different format, different consumer,
  different crate.
- **Boot script interpretation.** `.boot` / `.script` files drive
  release startup; that interpreter lives in `dreamvm-code-server`.
  Not a `.beam` file format; not in scope here.
- **WASM module loading.** A future `dreamvm-wasm-loader` would handle
  this. Each module format gets its own loader crate; `dreamvm-loader`
  is the BEAM-format loader.
- **Rust-native module loading.** Rust-implemented BIF modules are
  registered through the BIF inventory, not through this loader.
- **ETF I/O.** Encoding / decoding ETF terms is `erly-etf`. This crate
  consumes decoded terms from `erly-etf` through the `ParsedBeam` API;
  it does not own the encoder or decoder.
- **Code path management.** Resolving a module name to a file-system
  path is `dreamvm-code-server`'s job (v0.3+). `dreamvm-loader`
  accepts a fully-resolved `&Path`; the search is not its concern.

### Deferred (with engineering reason)

- **`Dbgi` chunk decode.** `erly_beam_format::ParsedBeam::dbgi()`
  surfaces debug info as a `DebugInfo` enum, but `ModuleRepr` does
  not carry it at v0.1. The only v0.1 consumer is `dreamvm-ir` /
  `dreamvm-interp` running `factorial`; neither needs abstract code
  or Elixir metadata. The field lands when a debugger or error-
  reporter crate needs per-instruction source mapping beyond what
  `LineTable` provides. *Engineering reason:* v0.1 has no debugger
  and no consumer of abstract code forms; carrying the (potentially
  large) `DebugInfo` payload in every `ModuleRepr` would waste memory
  on a field that nothing reads.
- **`FunT` (lambda / fun table) chunk.** Higher-order functions and
  `fun` literals require the lambda table for closure construction.
  The v0.1 acceptance test (`factorial(20)`) has no `fun` literals.
  *Engineering reason:* `dreamvm-ir` has no closure instruction at
  v0.1; adding `FunT` decode now would produce a field with no
  consumer, and the lambda layout interacts with the GC and process
  model that land at v0.2.
- **`Docs` (EEP 48 documentation) chunk.** Documentation-chunk
  decode is useful for tooling (IDE integration, `h/1` in a shell).
  *Engineering reason:* the EEP 48 chunk format is per-language
  (different encodings for Erlang docs vs Elixir docs vs Gleam docs);
  decoding it correctly without a documented schema target requires
  the per-language `dreamvm-bif-erlang` / future Elixir / Gleam BIF
  surfaces to settle their formatting conventions first. Carrying
  raw, unparsed `Docs` bytes in `ModuleRepr` would surface them as
  an opaque blob that any downstream tooling would have to re-parse;
  better to land the full decode alongside the first language-aware
  consumer.
- **Streaming / mmap load path.** `load_beam` reads the whole file
  into a `Vec<u8>` before parsing. A zero-copy mmap path is an
  optimization for large modules or hot-reload scenarios. *Engineering
  reason:* `ParsedBeam` borrows from its input slice; an owned wrapper
  variant is an open question in erly's scope doc. The mmap path
  lands when module load time appears in benchmarks as a bottleneck,
  which is not expected at v0.1 single-module scale.
- **Differential oracle vs `beam_disasm:file/1`.** Comparing
  `ModuleRepr::functions` shape (name, arity, instruction count per
  function) against the term produced by `beam_disasm:file/1` on each
  fixture. *Engineering reason:* the loader oracle requires a TOML oracle
  format that can encode arbitrary Erlang terms. The `.beam` files
  themselves ARE the OTP reference (compiled by the pinned `erlc`); any
  drift in `ModuleRepr` surfaces as a load or execution failure in the
  dreamvm-interp oracle tests. The v0.2 term notation parser now supports
  atoms and tuples, enabling `beam_disasm` output comparison. v0.6-IN.

## Definition of done (v0.1)

- `ModuleRepr`, `LoaderError`, `ModuleRegistry` types defined and
  public.
- `load_beam(path: impl AsRef<Path>) -> Result<ModuleRepr, LoaderError>`
  implemented and public.
- `parse_beam(bytes: &[u8]) -> Result<ModuleRepr, LoaderError>`
  implemented and public.
- `load_beam("factorial.beam")` succeeds; resulting `ModuleRepr` has:
  - `name` == atom `factorial`
  - `exports` contains `(fact, 1)`
  - `functions` is non-empty and contains the `fact/1` function body
  - `atoms` populated from the `AtU8` chunk
  - `literals` and `line_table` populated or absent per fixture
- `ModuleRegistry::register` + `ModuleRegistry::lookup` implemented;
  `lookup` by `&Atom` returns the registered `ModuleRepr`.
- `LoaderError` variants cover Io, BeamFormat, Disasm; all three
  surface distinct errors in tests.
- `ModuleRepr::atom_at(wire_idx: u32) -> Option<&Atom>` implemented;
  `atom_at(0)` returns `None`, `atom_at(1)` returns the module name.
- Tests via `dreamvm-test-fixtures`: `factorial.beam` committed; tests
  assert module name, export shape, non-empty instruction list, md5
  non-zero and deterministic.
- Scope doc bumped to `Status: ready` after the release-readiness walk
  per ADR 0005.

## Performance budget

- **`load_beam` on a typical application module** (~100 functions,
  ~500 instructions): under 5ms wall time on the benchmark host
  (single-threaded; no parallelism at v0.1). The factorial fixture is
  small; the budget is stated for a realistic production-module size.
- **`ModuleRegistry::lookup`**: target under 100ns (projected, not
  measured -- see the caveat below). BTreeMap lookup on
  `erly_symbols::Atom`; O(log n) in the number of registered modules.
  Deterministic iteration order is the trade-off against HashMap's O(1)
  average-case lookup. May switch to HashMap if profiling shows
  lookup as a hot path.
- **Memory per `ModuleRepr`**: not to exceed 4x the `.beam` file size.
  Decoded instructions are richer than raw bytes but the multiplier
  is bounded by the operand expansion in `erly-beam-disasm`.

`load_beam` is not on the hot path; it runs at module-load time, not
per-call, so load time is not a release gate for this crate. All three
numeric bounds above are projections from the chunk-decoding cost in
`erly-beam-format` and `erly-beam-disasm`; none has been measured by a
committed criterion harness. The harness (`cargo bench --bench
load_beam` against a committed `kernel.beam` from the pinned OTP fixture
set) lands when the loader gains a real-application-scale consumer whose
load time is observably on a critical path; until then the budget is
"don't be embarrassing," not a validated bound.

## Test strategy

- **Real fixtures via `dreamvm-test-fixtures`**: the five workspace
  fixtures (`arith`, `compare`, `exceptions`, `factorial`, `guards`)
  compiled from `.erl` source via `cargo xtask gen-fixtures` against
  the pinned OTP. Tests assert module name (all five), export list
  shape, function body non-emptiness, export-label/function-entry
  agreement, and that the decoded optional chunks (`imports`,
  `line_table`, `attributes`, `compile_info`) are populated for the
  factorial fixture.
- **Error-path tests**: constructed malformed inputs exercising each
  `LoaderError` variant. Non-BEAM bytes produce `BeamFormat`; a
  nonexistent path produces `Io`; a structurally valid BEAM with a
  corrupted Code sub-header (InstructionSet != 0) produces `Disasm`.
- **MD5 tests**: `parse_beam` on `factorial.beam` asserts the md5 is
  non-zero and identical across two independent calls (stability,
  not snapshot).
- **Differential oracle against C BEAM**: deferred to v0.2 per
  the Deferred section. The C2 oracle pass (dreamvm-interp) transitively
  validates loader correctness: if `ModuleRepr` is wrong, the interp
  oracle fails.
- **Registry tests**: register two modules; verify `lookup` returns the
  right one for each name; verify `lookup` of an unregistered name
  returns `None`.

## Runtime stance

Sans-io. `load_beam` performs one synchronous `std::fs::read` call
and then pure in-memory transformation. No `tokio`, `async-std`,
`mio`, or `socket2` dependencies. Per ADR 0002, foundation tier.

## Dependencies

- `erly-beam-format` (workspace path dep). IFF container parsing,
  chunk decode (atom table, export/import/local tables, literal table,
  line table, attributes, MD5).
- `erly-beam-disasm` (workspace path dep). Code chunk bytecode
  decode; produces the `Disassembly`, `Function`, `Instruction`,
  `Operand` types that `ModuleRepr::functions` carries. The loader
  re-exports `Operand` verbatim and does not interpret its variants;
  variant handling (including `Operand::BigInteger` -- the inline `i`-tag
  spill for integer literals wider than `i64`, which the disassembler
  yields instead of the historical `IntegerTooWide`) happens in
  `dreamvm-ir` lowering, where it promotes to `Repr::BigInt`. See
  `docs/crates/dreamvm-ir.md` (v0.5 A5).
- `erly-symbols` (workspace path dep). `Atom` type used as module
  name and registry key.
- `erly-etf` (workspace path dep). `Term` type used in
  `ModuleRepr::literals` (`Vec<Term>` from `LitT`) and
  `ModuleRepr::attributes` (`Option<Term>` from `Attr`).
- `thiserror` (workspace dep). `LoaderError` derive.

No DREAM-crate dependencies; this is a layer 4 foundation crate.

## Open questions

- **Should `ModuleRepr` own its `Function` data or borrow from a
  shared arena?** v0.1 owns (clones from `Disassembly`). A shared
  arena would avoid duplication when `dreamvm-ir` also holds the
  instruction data. Defer to v0.2 when the full dependency graph
  (loader -> IR -> interpreter) is in place and memory layout
  measurements are possible.
- **Registry concurrency model.** `ModuleRegistry` is a plain `BTreeMap`
  behind `&mut self` -- single-threaded access. The multi-scheduler shape
  needs either a `RwLock` or a persistent/immutable structure (similar to
  OTP's code server). v0.6-IN (multi-scheduler).
