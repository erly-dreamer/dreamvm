# `erly-beam`

**Layer:** 1 (`.beam` container, chunks, disassembler, and companion modules)

## Purpose and ownership

`erly-beam` parses IFF `FOR1`/`BEAM` containers, OTP 29 metadata chunks (`AtU8`, `Atom`, `Code`, `StrT`, `ImpT`, `ExpT`, `LocT`, `Attr`, `CInf`, `Dbgi`, `Docs`, `Line`, `Type`, `Meta`, `FunT`, `LitT`, `Recs`, `DbgB`, `DrmT`), `.ez` application archives, generic BEAM instruction streams (`disasm`), bundled companion `.beam` modules (`companion`), and synthesized companion `.beam` stubs plus `-dreamvm_spec_verified` attribute stamping (`stub_synth`: `synthesize_companion_stub`, `stamp_spec_verified`, `is_spec_verified`).

## Boundaries

- **In scope:** Zero-panic chunk decoding with pure-Rust `zlib-rs` literal decompression, OTP 26 to 29 instruction disassembly, `.ez` zip entry extraction, loadable companion `.beam` synthesis (`AtU8`, `Code`, `StrT`, `ImpT`, `ExpT`, `Attr`, `CInf`, optional `DrmT`), and non-destructive `Attr` stamping.
- **Out of scope:** 64-bit VM word specialization, inline caches, and two-generation module staging (`dreamvm-core-code`).

## Testing

Committed `.beam` fixtures across OTP 26 to 29, malformed chunk rejection tests, differential `beam_disasm:file/1` oracle comparisons, and live OTP `code:load_binary/3` / `beam_lib:chunks/2` validation for synthesized and stamped `.beam` modules.
