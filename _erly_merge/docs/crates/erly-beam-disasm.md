# erly-beam-disasm

- **Tier:** 3
- **Phase:** 9
- **Status:** ready (v0.1)
- **Depends on:** `erly-beam-format` (tier 2), `erly-etf` (tier 2),
  `erly-symbols` (tier 1).

## What this crate is

A disassembler for the BEAM generic-instruction stream. It reads the
`Code` chunk that `erly-beam-format` already exposes as raw bytes and
turns it into typed, resolved instructions: `move {atom, undef} {x,0}`
rather than a wall of tagged bytes. It is the missing decoder for the
one chunk `erly-beam-format` deliberately leaves opaque -- every other
structural chunk (`AtU8`, `ExpT`, `ImpT`, `LocT`, `LitT`, `Line`,
`Dbgi`) already has a decoder; `Code` is raw because disassembly is its
own concern with its own opcode table and its own oracle.

The reference is OTP `beam_disasm` (`lib/compiler/src/beam_disasm.erl`).
The opcode table is OTP `genop.tab` (`lib/compiler/src/genop.tab`). We
follow them; we do not guess bit layouts.

Caller profile: anyone building a static analyser, a bytecode-level
linter, a coverage/instrumentation tool that reasons about emitted
code, a "what BIFs does this module actually call" auditor, or a
teaching/forensic tool that wants to show what the compiler produced.
This is foundational toolbox surface -- nothing else in the workspace
decodes the instruction stream, and a third-party tool builder in the
BEAM-analysis domain expects to be able to.

## Scope

The crate decodes the `Code` chunk of a single module into a
`Disassembly`: the complete `FunT` table plus per-function instruction
lists, each instruction a typed opcode and a resolved operand list.
Operands are resolved against the tables `erly-beam-format` exposes
(atoms, imports, literals, lines) plus the `StrT` and `FunT` chunks this
crate decodes itself. The public lambda table includes entries that no
instruction references.

### Public API

```rust
/// Disassemble the `Code` chunk of an already-parsed module.
///
/// Resolves operands against the module's atom / import / literal /
/// string / lambda / line tables. The whole module is required (not
/// just the `Code` bytes) because resolution is not optional for a
/// disassembler -- a bare operand index is not a disassembly.
pub fn disassemble(beam: &ParsedBeam) -> Result<Disassembly, DisasmError>;

pub struct Disassembly {
    pub module: Atom,
    /// Always 0 (`BEAM_FORMAT_NUMBER`); validated on decode.
    pub instruction_set: u32,
    pub opcode_max: u32,
    /// The `Type` chunk's format version, or `None` when the module
    /// carries no `Type` chunk. Lets a caller mirror OTP's trust posture
    /// (trust v3/v4, discard v2) without re-parsing the chunk.
    pub type_chunk_version: Option<u32>,
    /// Every `FunT` entry in table order, including unused entries.
    pub lambdas: Vec<Lambda>,
    pub functions: Vec<Function>,
}

pub struct Function {
    pub name: Atom,
    pub arity: u32,
    /// Entry label (the label following `func_info`).
    pub entry: u32,
    pub instructions: Vec<Instruction>,
}

pub struct Instruction {
    pub op: Opcode,
    /// Operands in wire order. Semantic roles (which operand is the
    /// fail label, which is the destination) follow from the opcode;
    /// this crate does not regroup them the way `beam_disasm` does --
    /// see "Design choices".
    pub args: Vec<Operand>,
    /// Resolved source location, present only on `line` instructions
    /// whose index resolves against a `Line` chunk. The raw `u` index
    /// stays in `args`, so the faithful operand list is lossless; this
    /// surfaces the resolved `(file, line)` the way `beam_disasm`'s
    /// `{location, F, L}` does.
    pub location: Option<SourceLocation>,
}

pub struct SourceLocation {
    /// Source file. For a line in the module's own source this is the
    /// `CInf` `source` path (erly-beam-format's `LineFile::Source`,
    /// which the `Line` chunk cannot name on its own); for a line in an
    /// `-include`d / `-file` file it is the named entry from the `Line`
    /// chunk's file list.
    /// Shared across every location resolving to this module/table file.
    pub file: Arc<str>,
    /// 1-based line number.
    pub line: u32,
}

/// Typed opcode name + arity, from `genop.tab`.
pub struct Opcode {
    pub num: u8,
    pub name: &'static str,
    pub arity: u8,
    /// True for opcodes carrying a `-` prefix in `genop.tab`: still
    /// decodable (they appear in pre-OTP-24 `.beam`), no longer emitted.
    pub deprecated: bool,
}

pub enum Operand {
    /// `u` tag: untagged unsigned (counts, arities, flags, raw indices
    /// the opcode interprets). Resolved positions are upgraded to the
    /// variants below; everything else stays `U`.
    U(u64),
    /// `u` tag: untagged unsigned whose value exceeds `u64`. The `u`
    /// encoding is arbitrary precision too, and the compiler emits
    /// values past a machine word in `bs_match` bit-size positions (a
    /// `<<_:8, _:16#1_0000_0000_0000_0000>>` tail yields
    /// `{ensure_exactly, 2^64 + 8}`). C BEAM retags such an operand
    /// `TAG_o` and lets `ops.tab` decide (`bs_test_tail2 ... o => jump
    /// Fail`); we follow `beam_disasm.erl` and keep the value, so a
    /// consumer decides for itself what an out-of-word value means at
    /// the position it is reading. Rejecting here would make a module
    /// C BEAM loads unloadable.
    UOverflow(erly_etf::BigInt),
    /// `i` tag: inline signed integer literal that fits `i64`.
    Integer(i64),
    /// `i` tag: inline signed integer literal whose value exceeds `i64`.
    /// The compact-term `i` encoding is arbitrary precision; while large
    /// *literal terms* route through `LitT`, the compiler emits inline
    /// bignums in arithmetic-BIF operand positions (a `gc_bif '+'` with
    /// a `2^64` argument carries an inline `{integer, 2^64}`, not a
    /// `LitT` reference). Carried as the canonical `erly_etf::BigInt`
    /// wire shape (reused, not forked) so a caller can reconstruct the
    /// full-precision value; values that fit `i64` always stay
    /// `Integer`.
    BigInteger(erly_etf::BigInt),
    /// `a` tag: atom-table reference. `None` is the nil atom (index 0).
    Atom(Option<Atom>),
    XReg(u32),
    YReg(u32),
    /// `f` tag: code label. 0 is the "no fail label" sentinel.
    Label(u32),
    /// `h` tag: character (Unicode codepoint).
    Char(u32),
    /// `z=0`: IEEE-754 float (legacy; modern code uses `LitT`).
    Float(f64),
    /// `z=1`: operand list (select_val pairs, map K/V lists,
    /// init_yregs, bs_create_bin op-lists, bs_match command-lists).
    List(Vec<Operand>),
    /// `z=2`: floating-point register.
    FloatReg(u32),
    /// `z=3`: stack/heap allocation list.
    AllocList(Vec<Alloc>),
    /// `z=4`: literal-table reference, retaining its exact table index
    /// alongside the resolved term.
    Literal { index: LiteralIndex, value: Term },
    /// `z=5`: type-annotated register. The raw Type-table index is
    /// preserved and the external Type-table summary is resolved.
    TypedReg { reg: Box<Operand>, type_index: u32, typ: BeamType },
    /// Resolve-pass upgrade of a `u` operand in an external-call /
    /// bif position, via `ImpT`.
    ExtFunc { module: Atom, function: Atom, arity: u32 },
    /// Resolve-pass upgrade of a `u` offset+length pair in a
    /// `bs_put_string` / `bs_match_string` position, via `StrT`.
    String(Vec<u8>),
    /// Resolve-pass upgrade of a `u` lambda index in a
    /// `make_fun2/3` / `call_fun2` position, via `FunT`.
    Lambda(Lambda),
}

pub struct Alloc { pub kind: AllocKind, pub value: u64 }   // Words|Floats|Funs
pub enum AllocKind { Words, Floats, Funs }
/// Module-relative LitT ordinal. `new` does not validate table membership;
/// `disassemble` validates before constructing decoded operands.
pub struct LiteralIndex(u32); // new(u32), get() -> u32
pub struct Lambda {
    pub module: Atom, pub function: Atom, pub arity: u32,
    pub label: u32, pub index: u32, pub old_index: u32,
    pub num_free: u32, pub old_uniq: u32,
}

pub struct BeamType {
    pub kinds: Vec<BeamTypeKind>,
    pub numeric_range: Option<BeamTypeRange>,
    pub bitstring_unit: Option<u16>,
}

/// Numeric range metadata attached to integer / float type bits.
/// `low` / `high` are the decoded bounds.
pub struct BeamTypeRange {
    pub low: BeamTypeBound,
    pub high: BeamTypeBound,
}

/// Primary type bits decoded from the `Type` chunk entry.
/// Callers pattern-match on `BeamType::kinds` to determine
/// which value sets the register can hold at this program point.
pub enum BeamTypeKind {
    Atom, Bitstring, Cons, Float, Fun, Integer,
    Map, Nil, Pid, Port, Reference, Tuple, NativeRecord,
}

/// Bound endpoint for the numeric range metadata in a `Type` chunk entry.
/// Used as `BeamTypeRange::low` and `BeamTypeRange::high`.
pub enum BeamTypeBound {
    NegInf,          // negative infinity
    Value(i64),      // finite signed bound
    PosInf,          // positive infinity
}

/// Re-exports of the foreign vocabulary this crate hands back, so a
/// consumer needs no direct dependency on the defining crates:
/// `disassemble` takes a `ParsedBeam`, `DisasmError::ChunkDecode`
/// sources a `BeamError`, `DisasmError::MalformedCompileInfo` carries a
/// `TermDescription`, `Operand::{BigInteger, UOverflow}` carry `BigInt`,
/// `Operand::Literal` carries `Term`, and `Disassembly::module` is an
/// `Atom`. `LiteralIndex` is defined by this crate because it names a
/// compact-term reference into the module's `LitT` table.
pub use erly_beam_format::{BeamError, ParsedBeam};
pub use erly_etf::{BigInt, Term, TermDescription};
pub use erly_symbols::Atom;
```

`probe()` is not provided: this crate does not detect a file format; it
operates on an already-parsed `ParsedBeam`. (ADR 0018 is about
file-reading crates choosing their format; not applicable.)

### Executable instruction decoding

The executable entry accepts the final chunk index produced by
`ParsedBeam::parse_executable` and the already decoded sibling tables:

```rust
pub struct ExecutableTables<'a> {
    pub imports: &'a [Import],
    pub literals: &'a [Term],
    pub lines: Option<&'a LineTable>,
}
pub fn disassemble_executable(
    beam: &ParsedBeam,
    tables: ExecutableTables<'_>,
) -> Result<Disassembly, DisasmError>;
```

`Import` and `LineTable` are re-exported beside the existing input vocabulary.
The caller lends tables decoded from the same selected module; no source term
is retained or re-encoded. Both entry points share instruction decoding,
function chunking and positional resolution. Executable decoding starts at
checked `4 + SubSize`, requiring the known header fields inside the declared
header. It validates supported Type versions 3 and 4; absent and ignored
versions use ERTS's any-type fallback without indexing their untrusted body.
Literal, import, lambda and string references retain their existing validation.
An invalid declared executable header returns `InvalidCodeHeaderSize {
declared: u32, available: usize }`; a physically short known header retains
`CodeHeaderTruncated`.

Compile metadata remains the caller's raw reflection data. Executable line
locations use the implicit module name plus `.erl`, as ERTS
`beam_file.c::parse_line_chunk` specifies, and retain named Line-table files.
The existing `disassemble` tooling entry still interprets compile source names,
uses its original header projection and preserves its Type-version contract.

### Format details (precise)

**Code sub-header (20 bytes).** `<<SubSize:32, InstructionSet:32,
OpcodeMax:32, NumLabels:32, NumFunctions:32>>`. `SubSize` is 16 (the
count of the four words after it). `InstructionSet` is always 0
(`BEAM_FORMAT_NUMBER`, `genop.tab`); a non-zero value is a typed error.
The opcode stream starts at byte 20. (`beam_disasm.erl` skips these
five words; `beam_file.c` confirms `code.data = head + head_size`.)

**Operand encoding (compact term).** First byte's low 3 bits are the
tag (`u/i/a/x/y/f/h/z` = 0..7). Value size:
- bit 3 clear: 4-bit value in bits 4-7 (one byte).
- bit 3 set, bit 4 clear: 11-bit value = `((b & 0xE0) << 3) | next`
  (two bytes).
- bits 3 and 4 set: `n = b >> 5`; if `n < 7`, `n + 2` value bytes
  follow; if `n == 7`, a nested `u` operand gives `len + 9` value
  bytes. Value bytes are big-endian; for the `i` tag a set high bit
  means two's-complement negative.

**Extended tag (`z`).** Sub-type from bits 4-7 of the first byte:
`0` float (8 bytes BE), `1` list, `2` fp-register, `3` alloc-list,
`4` literal index, `5` type-annotated register. (`beam_disasm.erl`
`decode_arg` / `decode_z_tagged` / `decode_alloc_list` / `decode_tr`.)

**Opcode table.** `genop.tab` maps opcode number -> `name/arity`; a
leading `-` marks a deprecated opcode that still appears in older
`.beam` files and must remain decodable. The table is embedded as
static data covering the full supported OTP 29 range, opcodes 1-191.

**Function chunking.** The flat stream is split on the
`label`/`func_info`/`int_code_end` structure into per-function lists
(`get_function_chunks` in the reference).

**Resolve pass.** Atom, literal, float, fp-reg, alloc-list, and list
operands resolve uniformly (no opcode knowledge). A literal retains its
zero-based `LitT` index alongside the resolved term, including when it
appears inside a nested operand list. Equal terms at different table
positions remain distinguishable. Three resolutions
need a bounded per-opcode table: import index -> `ExtFunc` (the
`call_ext*` / `bif*` / `gc_bif*` family), string offset+len ->
`String` (`bs_put_string`, `bs_match_string`, and the `{atom,string}`
segments inside a `bs_create_bin` op-list), lambda index ->
`Lambda` (`make_fun2`, `make_fun3`, `call_fun2`). Each lambda keeps both
the compiler-assigned `Index` word and its zero-based table position,
which `beam_disasm` exposes separately as `OldIndex`. `FunT` is decoded by
this crate: `<<Count:32, [<<NameIdx:32, Arity:32, Label:32, Index:32,
NumFree:32, OldUniq:32>>]>>` (`beam_dict.erl`).

An over-wide `u` remains a valid value operand, but cannot name a
lambda table entry: `make_fun2`, `make_fun3`, and integer-form
`call_fun2` reject it as `LambdaIndexTooWide` because every `FunT`
ordinal originates as `u32`.

The same decoded `FunT` vector is borrowed while instruction operands
resolve and then moved into `Disassembly::lambdas`. It is not decoded a
second time. Keeping the complete table matters for loaders and static
analysers because a valid module may carry entries that no instruction
currently references.

**Module-source name (`CInf` `source`).** `LineFile::Source` entries in
the `Line` chunk name no file of their own; the name is the `source`
key of the `CInf` compile-info proplist, exactly as `beam_disasm.erl`
reads it (`filename:basename(proplists:get_value(source, CompInfo,
""))`). Two absences are tolerated and leave the name empty, matching
that `""` default: no `CInf` chunk at all, and a `CInf` proplist with
no `source` key. Everything else is a typed error rather than an empty
filename -- a `CInf` payload that will not decode as ETF surfaces
`ChunkDecode { table: "CInf", .. }`; a payload that is not a proper
list, or a `source` value `erly_etf::decode_string` rejects (an
integer, an improper list, an out-of-range code point), surfaces
`MalformedCompileInfo { what, got }`. Substituting `""` would fabricate
an empty `SourceLocation.file` for every line in the module, which is
the "fallback to unknown" shape `docs/stewardship/resilience.md` rules
out. OTP is the reference for the absence case only: `filename:
basename/1` is liberal about the chardata it flattens (on OTP 29
`filename:basename([16#110000])` returns `[1114112]`), so it is not a
validator.

The `source` value is decoded with `erly_etf::decode_string`, which
also accepts `Term::Binary`. `erly-beam-diff`'s
`extract_compile_info_string` deliberately does *not*: it screens the
binary shape out and reports a difference. The asymmetry is intended.
This crate renders a best-effort name for a human reading a
disassembly, and rendering the bytes of a `<<"...">>` `source` is the
useful answer; beam-diff compares two modules for equality, where
silently equating `"foo.erl"` with `<<"foo.erl">>` would hide a real
difference between them.

## Out of scope

### Out of domain

- **Re-assembly (encode direction).** This crate decodes. Emitting a
  `Code` chunk is the assembler's job; there is no erly assembler and
  no audience for one. Round-trip property tests are therefore
  N/A; correctness rests on the differential oracle (the decode is the
  whole product, and `beam_disasm` is the reference for it).
- **Control-flow / data-flow analysis over the instructions.** That is
  callgraph / dataflow analysis crates' domain (in downstream analysis
  tooling or future substrate crates). This crate produces the typed instruction
  stream they would consume; it does not interpret it.
- **Semantic operand regrouping.** `beam_disasm` reshapes instructions
  into per-opcode tuples (pulling out fail labels, live counts). We
  keep operands in faithful wire order; callers that want the
  semantic shape layer it on top using opcode knowledge. (Design
  choice, below.)
- **Full `beam_types` lattice lowering.** The wire format's `Type`
  chunk external table is fully decoded: primary type bits, numeric
  bounds, and bitstring unit, matching what OTP's `beam_disasm`
  renders as `{tr, Reg, Type}`. Lowering that summary into the full
  OTP `beam_types` semantic lattice (tuple-field, map-field,
  native-record, and compiler-internal type semantics) is type
  analysis, not disassembly. That belongs in `erly-types` (ready
  v0.1), the focused crate for lattice algebra.

## Definition of done for v0.1

- `disassemble(&ParsedBeam)` decodes every active opcode in the
  supported OTP 29 range, all six extended tags, and all size
  encodings.
- Operands resolved: atoms, literals, imports (`ExtFunc`), strings,
  lambdas (`Lambda`), typed registers (`TypedReg` via the `Type`
  chunk), lines attached where the `Line` chunk is present.
- Deprecated opcodes decode (generic path) without panicking.
- Differential oracle (ADR 0008) green against `beam_disasm:file/1`
  over a real multi-construct fixture corpus (see Test strategy).
- Corrupt / truncated `Code` bytes produce typed `DisasmError`, never a
  panic (trust model below).
- Scope doc matches the shipped public API; layer registered in
  `crates/xtask/src/main.rs`; `just preflight` green.

## Trust model

Format-crate tier. Inputs are user-supplied bytes from the user's own
toolchain. Caps and bounds fail clean on corrupt/truncated input: a
short read mid-operand, an opcode number above the table, an arity that
overruns the stream, a string offset past `StrT`, a literal index past
`LitT` -- each is a typed `DisasmError` variant carrying enough context
to locate the fault, never a panic and never a fabricated value. Not
tuned to defeat an adversary crafting malicious bytecode (out of scope
per the project trust model); tuned to fail honestly on the corrupt
output of a real compiler or a truncated file.

## Performance budget

Workload: disassemble one module's `Code` chunk. Cold path (a tool
runs over a release's worth of `.beam` files once). Budget:
"don't be embarrassing" -- linear single pass over the byte stream,
operands resolved by direct table indexing, no quadratic rescans. No
per-instruction filename allocation: module source and Line-table
file names are each allocated once as `Arc<str>` and shared by all
resolved locations. Compact multi-byte integers borrow the opcode
stream and decode directly into scalar values; only integers outside
`i64` allocate `BigInt` digits. Per-function instruction vectors reserve
their exact partition length before the single distribution pass, and
flat stream decoding uses a conservative byte-length capacity hint.
`benches/disassemble.rs` measures a committed
line-bearing real BEAM module; no release-wide benchmark gate is
required at v0.1.

## Test strategy

- **Differential oracle** (`tests/disasm_oracle.rs`, 3 tests,
  ADR 0008, the spine): `cargo xtask gen-beam-disasm-oracle`
  reads committed `.beam` fixtures built against the pinned
  toolchain and captures `term_to_binary(beam_disasm:file(Bytes))`
  per module. The Rust test decodes the oracle ETF and compares
  structurally against our `Disassembly` through an adapter that
  maps `beam_disasm`'s tuple shapes onto ours (the adapter is the
  explicit, reviewed bridge between the two operand models). The
  corpus must exercise: external calls (`ExtFunc`), `select_val`
  lists, maps, binary construction (`bs_create_bin`) and matching
  (`bs_match`), `make_fun`, `init_yregs`, gc_bif, bif3, float ops,
  strings, native-record create / update / match / access shapes,
  inline `i`-tag integers beyond `i64` (`gc_bif '+'` with a
  `+/-2^64` argument -> `Operand::BigInteger`), `u`-tag operands
  beyond `u64` (`bs_match` `{ensure_exactly, 2^64 + 8}` ->
  `Operand::UOverflow`, with `2^31 + 8` and `2^63 + 8` holding the
  in-word and past-`i64` boundaries), and a module with
  a `Line` chunk. A decode-only oracle is correct here because
  there is no encode direction (see Out of domain).
- **Smoke tests** (`tests/disasm_smoke.rs`): committed fixtures establish
  module decoding, nonempty instructions and function definitions. Repeated
  line locations additionally assert a shared filename value and `Arc`
  allocation identity. One test
  patches `disasm_corpus_core.beam`'s `CInf` chunk with a `source`
  path carrying a non-ASCII code point and asserts the resolved
  `SourceLocation.file` survives it. OTP stores that value as a
  list of code points, not UTF-8 bytes. Another test changes the first
  `FunT` entry's `Index` word while keeping its table position fixed and
  asserts both values survive independently. Executable cases distinguish
  metadata and header admission from tooling, retain table-reference checks
  when types are ignored, and validate structure before instruction decoding.
  Debug-record cases validate known roles and accept structurally valid
  unknown kinds.
- **Criterion benchmark.** `benches/disassemble.rs` repeatedly
  disassembles the line-bearing `disasm_corpus_core.beam` fixture.
- **Corrupt-input tests** (`tests/disasm_corrupt.rs`, 29 tests):
  one test per typed error: truncated operand, opcode past table,
  arity overrun, out-of-range string/literal/lambda index,
  non-label/line instruction before the first `func_info` -> each
  its typed error. Includes a source-chain test asserting a
  sibling-chunk failure surfaces `ChunkDecode` carrying a
  downcastable `BeamError` source, and one test per malformed `CInf`
  `source` shape (undecodable payload, non-proplist payload,
  non-string value, improper list, out-of-range code point) plus the
  tolerated no-`source`-key case.
- **Inline unit tests**: `src/operand.rs` (30 tests,
  size-encoding boundary cases for all operand tag families --
  4-bit, 11-bit, multi-byte, `n==7` nested-length; extended-tag
  decoding; `i`-tag `i64`/`BigInteger` boundary at exactly
   `i64::MAX` and beyond; `u`-tag `u64`/`UOverflow` boundary including
   the zero-padded nine-byte encoding of `u64::MAX`, and the same wide
   magnitude under the `a` tag rejecting as `IntegerTooWide` because an
   atom-table index has no arbitrary-precision reading);
   `src/types.rs` (18 tests, `Type`-chunk
   decoding: primary-type bit expansion per version (v26/v27/v29),
   numeric range bounds, bitstring unit metadata, any-type sentinel
   validation, version header reads); `src/opcodes.rs` (3 tests, opcode
  table coverage -- all 191 OTP-29 opcodes present,
  deprecated-opcode name lookups).
- **Fuzz target.** Deferred (engineering reason: fuzz harness and
  corpus infrastructure are not yet in the workspace -- the same honest
  deferral as `erly-beam-format` and `erly-etf`; per
  `test-discipline.md` "no fuzz infra in the workspace yet" is
  acceptable). In the interim the operand decoder's reject cases are
  covered by named corrupt-input unit tests and the decode is pinned by
  the differential oracle. Lands with the workspace fuzz infra.
- **Pre-OTP-25 binary-match opcode coverage.** The oracle reshape
  handlers for `bs_get_integer2`, `bs_get_binary2`, `bs_skip_bits2`,
  `bs_test_tail2`, `bs_test_unit`, and `bs_match_string` are
  verified against `beam_disasm.erl` but are not exercised by any
  oracle fixture: the mise-pinned OTP (29) compiles all
  binary-match patterns to the newer `bs_match` instruction
  (introduced in OTP 25), so no fixture in the corpus exercises
  the older opcodes. Those handlers exist to disassemble pre-OTP-25
  `.beam` files correctly. By contrast, `raise`, `call_fun2`, and
  the bs UTF opcodes (`bs_get_utf8`, `bs_skip_utf8`,
  `bs_get_utf16`, `bs_skip_utf16`, `bs_get_utf32`, `bs_skip_utf32`,
  `bs_utf8_size`, `bs_utf16_size`, `bs_put_utf8`, `bs_put_utf16`,
  `bs_put_utf32`) do appear in the oracle corpus and are pinned by
  real fixtures. *Trigger:* the multi-OTP-toolchain matrix
  (`otp-matrix.toml` + `just preflight-matrix`) gains a pre-OTP-25
  row whose compiled `.beam` corpus exercises the older opcodes,
  at which point the oracle gains the missing differential coverage
  with no code change to `erly-beam-disasm`.

## Runtime stance

Sans-io, no async, no salsa (ADR 0002 / 0003). Pure function over
already-parsed bytes. No logging (foundation tier returns data).

## Open questions

- **Semantic instruction view.** Whether a later layer (or this crate
  behind a feature) should offer the `beam_disasm`-style regrouped
  shape (named fail label, destination register) on top of the faithful
  operand list. Speculative ergonomics: the faithful list is the
  lossless primitive, the regrouped view is derivable from it, and the
  shape would follow whatever a caller's analysis needs. Not a
  completeness gap per the scope-and-completeness bar.

## Notes on design choices

**Faithful operands over `beam_disasm`'s regrouping.** `beam_disasm`
emits a different tuple shape per instruction family (`{test, Name,
Fail, Args}`, `{gc_bif, Name, Fail, Live, Args, Dst}`, ...). That zoo
exists because Erlang has no enums; in Rust it would be 50+ struct
variants encoding opcode knowledge that belongs in the caller, not
the decoder. We keep `Instruction { op, args }` with operands in wire
order and a rich `Operand` enum. Nothing is lost -- the non-uniformity
of those instructions lives in the *operand* encoding (extended-tag
lists, alloc-lists), which the `Operand` enum represents directly. A
caller that wants "the fail label of this test" reads it from the
known operand position for that opcode. The oracle test owns the
explicit mapping between the two models, which is where the
correspondence should be pinned.

**Whole-module input.** `disassemble` takes `&ParsedBeam`, not raw
`Code` bytes, because a disassembly with unresolved atom/import/literal
indices is not a disassembly -- resolution is the product, and it needs
the sibling chunks. This keeps the crate at layer 3 (over
`erly-beam-format`) and matches `beam_disasm:file/1`'s whole-file
shape.

### Executable structural validation

`validate_executable_structure(&ParsedBeam, &[Term])` validates the selected
Code header, FunT, Type and DbgB structure without decoding Code instructions
or interpreting compile metadata. The caller lends the already decoded literal
table from the same selected module. This serves ERTS module-digest queries,
whose admission precedes instruction validation and metadata ETF decoding.

DbgB version 1 is a bounded traversal of the existing compact operand reader.
It validates the original call-2 entry grammar, frame boundaries, ordered
variable and call records, declared counts and referenced atoms and literals.
It does not construct a debugger AST or retain a second metadata authority.
Other DbgB versions are ignored after their version word, as in ERTS.
Tooling continues to preserve DbgB as opaque bytes.
