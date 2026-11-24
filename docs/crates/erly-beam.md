# `erly-beam`

**Layer:** 1 (`.beam` container, chunks, disassembler, and companion modules)

## Purpose and ownership

`erly-beam` parses IFF `FOR1`/`BEAM` containers, OTP 29 metadata chunks (`AtU8`, `Atom`, `Code`, `StrT`, `ImpT`, `ExpT`, `LocT`, `Attr`, `CInf`, `Dbgi`, `Docs`, `Line`, `Type`, `Meta`, `FunT`, `LitT`, `Recs`, `DbgB`), `.ez` application archives, generic BEAM instruction streams (`disasm`), and synthesized/embedded companion `.beam` modules (`companion`).

## Boundaries

- **In scope:** Zero-panic chunk decoding with pure-Rust `zlib-rs` literal decompression, OTP 26 to 29 instruction disassembly, `.ez` zip entry extraction, and loadable companion `.beam` synthesis.
- **Out of scope:** 64-bit VM word specialization, inline caches, and two-generation module staging (`dreamvm-core-code`).

## Testing

Committed `.beam` fixtures across OTP 26 to 29, malformed chunk rejection tests, and differential `beam_disasm:file/1` oracle comparisons.
