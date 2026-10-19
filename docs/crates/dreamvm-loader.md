# dreamvm-loader

Layer: 4 (see `crates/xtask/src/main.rs::layer_map`)

`dreamvm-loader` turns a BEAM file into the representation that `dreamvm-ir`
lowers for execution. It joins the lower-level erly format and disassembly
crates behind one small DREAM-facing API.

## Public contract

- `parse_beam(&[u8])` parses and validates an in-memory BEAM file.
- `load_beam(path)` reads a file synchronously, then delegates to
  `parse_beam`.
- `ModuleRepr` owns the decoded module data needed by lowering.
- `PortableModuleLiteralImage` owns the decoded `LitT` roots in exact source
  order before any runtime VM identity exists.
- `LoadedModuleInfo` is the small, durable subset that an installed code
  generation retains after lowering: its canonical module name, OTP module
  MD5, and optional compiler-emitted `on_load` MFA.
- `LoaderError` preserves the boundary that failed: filesystem access, BEAM
  container or structural decoding, instruction decoding, the obsolete atom
  table policy, native-record decoding, or `DbgB` debugger metadata decoding.

`ModuleRepr` contains:

- the module name and atom table;
- export, import, and local-function tables, plus the complete ordered `FunT`
  declarations including unused rows;
- decoded functions and their source locations;
- the exact portable `LitT` image, attributes, compile information, and line
  information;
- decoded version-1 `DbgB` debugger metadata (`RawDebugInfo`) with frame size,
  variable mappings, and call entries;
- the `Type` chunk version used by IR lowering's trust decision;
- a typed SHA-256 identity of the exact complete accepted `.beam` byte stream;
- the module digest used by `beam_lib:md5/1` and `code:module_md5/1`;
- OTP 29 native-record definitions from the `Recs` chunk, including the exact
  `LitT` index selected by each table-backed default.

Lowering carries the complete ordered import table into the top-level
`DreamModule::imports` field, including declared imports that no instruction
currently reaches. Relocatable artifacts preserve that field so runtime
linkage and ETF export-entry visibility do not depend on reflection metadata or
on scanning lowered call sites.

The complete `FunT` table crosses this boundary once from
`erly-beam-disasm`. `dreamvm-ir` validates every row and builds the canonical
projection; the loader does not decode the chunk again or own a runtime
resolver.

### Portable literal provenance

`ModuleRepr::literal_image` is one immutable
`PortableModuleLiteralImage`. Its root namespace is the decoded `LitT` table
in exact source order. Equal values at different table positions remain
different roots; this boundary never searches by value or replaces one
occurrence with an equal entry.

Every decoded `z=4` instruction occurrence retains its module-relative
`LiteralIndex` beside the resolved `erly_etf::Term`, including occurrences
nested inside operand lists and select tables. The index constructor itself
does not prove membership in a particular image. Disassembly validates the
source reference, and IR lowering checks that the retained value still agrees
with the exact image entry before admitting the occurrence.

The `Recs` decoder preserves the same law independently. A table-backed record
default is `RawRecordDefault::Literal { index, value }`; it checks the source
index against `LitT` before narrowing it to `LiteralIndex`. Inline integer and
atom defaults remain portable ETF values and do not invent a source index.

The loader owns only portable decoded data. The literal image contains no
DREAM `Term`, process heap, Fragment, VM identity, or installed-generation
authority. `dreamvm-ir` may share the source image and extend its own complete
portable image, but runtime qualification, storage, and generation lifetime
belong above this crate.

The public representation owns its data. Callers may drop the source bytes as
soon as parsing returns.

Callers may derive `LoadedModuleInfo` from a successfully parsed `ModuleRepr`
before dropping that full decoded representation. The `on_load` identity comes
from the compiler-emitted instruction at the declared function entry, not from
the attributes chunk: OTP's compiler removes the source attribute while
assembling the module. The typed MFA records the arity-zero entry that OTP
permits for `-on_load`.

`RawBeamSha256` and `BeamSourceIdentity::{RawBeam, Synthetic}` are the
canonical source-provenance types. `parse_beam` computes one `RawBeam` identity
after every fallible decode succeeds, over the caller's complete accepted input
slice. `Synthetic` is reserved for hand-built representations that have no raw
byte stream. Raw SHA-256 is intentionally separate from OTP's module MD5: MD5
covers OTP's selected significant chunks for module compatibility, while raw
identity changes when any input byte changes and is suitable for artifact or
cache validation.

`RawBeamSha256::digest` is the narrow exception for persistent-artifact
admission. It hashes the exact already-selected fallback bytes before deciding
whether BEAM parsing is necessary; it does not by itself claim that arbitrary
bytes are a valid module. Ordinary loading continues to obtain raw identity
only from a successful `parse_beam`.

The BootImage boundary references `RawBeamSha256` and `LoadedModuleInfo` rather
than defining another module-source identity. `RawBeamSha256::new` lets a
validated artifact decoder reconstruct that exact value from canonical digest
bytes; ordinary BEAM loading still obtains it from `parse_beam`. The loader does
not own the artifact envelope, its relocatable IR payload, source selection, or
installed module generations.

## Validation and errors

`erly-beam-format` validates the IFF container and structural chunks.
`erly-beam-disasm` validates and decodes the instruction stream. The loader
adds DREAM's policy checks and assembles their output without panicking on
malformed input.

Compact integers that OTP's instruction reader retags as `TAG_o` cross the
erly boundary as `Operand::UOverflow`. The loader preserves that typed operand
instead of rejecting the complete module. IR lowering then applies the
instruction-position contract: a positive overflow in a combined `bs_match`
bit-count position is a valid, semantically unsatisfiable pattern, while an
overflow in a live count, unit, register, literal value, or other bounded field
is a typed error. This division mirrors OTP's valueless operand handling
without letting a wide value silently truncate.

For fixed combined integer and binary commands, the semantic bit count is the
complete `size * unit` product. A positive product outside
`BinaryMatchContext`'s `usize` position domain is likewise unsatisfiable and
lowers to the operand-free failure marker. `ensure_at_least` keeps its separate
meaning: the size is a fixed bit prefix and the unit constrains the remaining
residue, so lowering does not multiply those operands.

Pinned OTP emits this combined-list shape only for `ensure_exactly`; other
wide source field sizes remain on the standalone matching opcodes. Preserving
the operand here lets the IR enforce both the reachable rule and the defensive
contract for hand-assembled combined commands, including individually bounded
fixed-size operands whose product is not representable.

DREAM follows OTP in rejecting a module that has only the obsolete Latin-1
`Atom` table. Modern modules use `AtU8`.

Full executable admission also checks each `put_record` with a direct local
atom identity and nil source against these decoded definitions. A missing
name, absent chunk or empty chunk returns `MissingLocalRecordDefinition`
before a replacement module is published. This follows OTP's
`generators.tab::create_local_record` transformation. External or dynamic
creation and updates retain their runtime validation. Structural module-digest
queries do not inspect these instruction references.

The native-record decoder accepts version 0 of the OTP 29 `Recs` format. It
checks the definition opcode, operand shapes, table indices, boolean export
marker, declared record and field counts, and end of input. Counts are bounded
by the bytes remaining before memory is reserved, so a small malformed chunk
cannot request an allocation based solely on an untrusted header value.

Its compact-integer operands share one reader, as OTP's
`beamreader_read_tagged` does, so the `u` and `i` acceptance boundaries cannot
drift apart. A magnitude is bounded by its raw byte count rather than its
significant one: leading zero bytes buy an operand no extra width. Multi-byte
integers that cannot be a fixnum are additionally required to be normalized,
matching the corrupt-file rejection in OTP's `marshal_integer`. An
extended-length size prefix may nest, and the chain is walked iteratively, so a
chain long enough to exhaust a native stack still returns a typed error.
For a `z=4` field default, the decoder resolves and bounds-checks the exact
`LitT` position before constructing its `LiteralIndex`; equal defaults at
different positions retain different indices.

Malformed bytes are returned as typed errors. The loader does not try to
salvage a partially decoded module.

Line-table handling follows OTP's version boundary. A well-formed version-0
`Line` chunk is decoded, a malformed version-0 chunk is rejected, and an
unknown nonzero version is accepted while its line information is discarded.
Native-record compact-integer diagnostics identify the first byte of the
failing operand even when the decoder consumed its complete magnitude before
discovering the range error.

### Compressed executable input

The shared executable entry point accepts compiler-produced whole-file gzip
streams before the existing IFF parser. It retains only the declared first
FORM, using checked length arithmetic and fallible chunk-sized storage growth.
It validates the complete gzip stream, including subsequent members and their
trailers, while discarding decoded bytes outside the FORM through fixed scratch
storage. No additional default decompression quota is imposed. Invalid framing,
truncated streams, CRC errors, and storage refusal return typed loader errors.
Raw SHA-256 covers the complete original input; module MD5 covers the decoded
significant chunks. This follows OTP prepare_loading/2 and beam_file.c iff_init.

### Executable interpretation and tooling

The executable entry uses erly's shared IFF walk with final-occurrence chunk
selection before atom or sibling-table decoding. A modern atom table supersedes
an obsolete table for both lookup and runtime MD5. Empty optional tables are
absent, and an unused string table may be omitted. Instructions still validate
all referenced import, literal, lambda and string entries.

The loader lends its decoded imports, literals and line table to the shared
instruction decoder. Executable bytecode begins at the declared Code-header
end after validating the known fields and bounds. Type versions 3 and 4 are
validated; absent and incompatible versions use the any-type fallback while
preserving encoded register indices. Arbitrary well-formed compile metadata
remains reflection data. Implicit executable line filenames use the module name
plus `.erl`; named Line-table files retain their names.

The ordinary erly tooling parse and disassembly APIs keep their own chunk,
source-name and header projections. The executable differential uses actual
loading, execution, reflection and runtime MD5 rather than treating tooling
output as a certificate of executable admission. Remaining concrete gaps stay
in the [parity register](../reference/otp-parity-gaps.md#address-parity-gaps-to-close).

## Boundaries

This crate owns BEAM-to-`ModuleRepr` decoding and the format-derived
`LoadedModuleInfo` projection. It does not own:

- module-name or code-path resolution;
- installed-module lifetime, current/old version management, or concurrency;
- IR lowering or instruction execution;
- BootImage envelope or relocatable-IR encoding;
- ETF encoding and decoding;
- application resource files, boot scripts, or release assembly.

Those responsibilities live in `dreamvm-code-server`, `dreamvm-sched`,
`dreamvm-ir`, the runtime crates, and the relevant erly format crates. In
particular, module registries and generation transitions belong with code
ownership. The loader defines the metadata value they retain but does not
maintain a second registry of parsed modules.

The loader exposes the runtime-oriented subset of a BEAM file. Tooling metadata
such as `Dbgi` and `Docs` is not copied into every `ModuleRepr`; consumers of
those chunks should define a representation at the tooling boundary instead of
adding opaque payloads here by default.

## Runtime stance

Parsing is synchronous, deterministic, and independent of an async runtime.
`load_beam` performs one `std::fs::read`; `parse_beam` is an in-memory
transformation. Callers that need non-blocking filesystem access should read
the bytes in their runtime and call `parse_beam`, as
`dreamvm-code-server::async_loader` does.

## Tests

The crate tests real modules from `dreamvm-test-fixtures` for module identity,
tables, function bodies, optional metadata, exact raw SHA-256, MD5 stability,
installed-generation metadata including compiler-emitted `on_load`, and OTP 29
native records. Real-fixture mutations prove that an unknown `Line` version
loads without line data while a malformed version-0 table is rejected. A valid
ignored-chunk variant proves that two inputs may share OTP module MD5 while
retaining different raw identities. Its committed differential oracle projects
module names, exports, function metadata, the import and local tables, module
attributes, compile info, and the literal table from pinned OTP's
`beam_disasm:file/1` and `beam_lib:chunks/3`, then compares each field with
`ModuleRepr`. Terms are compared through a canonical rendering both sides
emit: integers in hex, floats as IEEE-754 bits, and no printable-list
heuristic, so a term has exactly one spelling. `cargo xtask
gen-loader-oracle` is the authoritative way to refresh that projection.

Constructed inputs cover container errors, disassembly errors, the obsolete
atom-table policy, and native-record structural invariants. Focused record
tests prove that equal `LitT` values selected by different defaults preserve
their distinct source indices.

The fuzz target under `crates/dreamvm-loader/fuzz` calls `parse_beam` with
arbitrary bytes. Any panic is a bug; malformed input should return an error.

## Dependencies

- `erly-beam-format`: IFF and structural-chunk parsing, decoded metadata, and
  the module digest.
- `erly-beam-disasm`: instruction decoding and the public instruction types.
- `erly-etf`: portable values stored in literals, attributes, compile
  information, and native-record defaults.
- `erly-symbols`: canonical atom identity.
- `sha2`: exact complete-input source identity.
- `thiserror`: typed error reporting.

The crate has no dependency on another DREAM runtime crate.

### Raw module-digest queries

`beamfile_module_md5(&[u8])` validates the selected executable structural
chunks and returns their module digest without constructing `ModuleRepr` or
walking Code instructions. It shares executable chunk selection and the
format/disassembly structural readers with loading. Literal, Line, native
record and versioned debug records are validated; raw Attr and CInf metadata
are not decoded as ETF at this earlier admission phase.

This entry accepts raw IFF bytes. The real `code:module_md5/1` wrapper owns
whole-file decompression; `erts_internal:beamfile_module_md5/1` returns
`undefined` for compressed bytes. Raw chunk extraction does not use this
structural-query entry point; its existing behavior is unchanged.
