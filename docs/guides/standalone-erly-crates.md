# Standalone `erly-*` crates

The `erly-*` crates in `crates/erly-*` let Rust tools read and write compiled
`.beam` modules, Erlang External Term Format (`term_to_binary/1`) payloads,
source syntax trees, static type signatures, distribution frames, and crash or
trace files without starting a virtual machine. Every crate is licensed under
`Apache-2.0`, uses `#![forbid(unsafe_code)]`, and compiles independently of the
`dreamvm-*` runtime crates.

Use them in linters, release auditors, IDE tools, or observability agents for
stock Erlang, Elixir, and Gleam projects as well as DREAM applications. For a
complete runnable project, see
[`examples/14-standalone-erly-inspector/`](../../examples/14-standalone-erly-inspector/).

## Add `erly-*` dependencies

Until the crates are published to crates.io, depend on them by path from a DREAM
checkout:

```toml
[dependencies]
erly-beam = { path = "../dreamvm/crates/erly-beam" }
erly-etf = { path = "../dreamvm/crates/erly-etf" }
erly-symbols = { path = "../dreamvm/crates/erly-symbols" }
```

## Inspect a `.beam` module and round-trip ETF bytes

The snippet below parses a `.beam` byte slice with `ParsedBeam::parse` (which
validates `FOR1`/`BEAM` headers and transparently decompresses gzip-wrapped
`.beam` streams), reads its export and import tables, computes its
OTP-compatible module MD5 digest, and round-trips an Erlang External Term Format
(`131`) summary tuple with `erly_etf`:

```rust
use erly_beam::{ParsedBeam, module_md5_from_chunks};
use erly_etf::{Term, decode_with_prefix, encode_with_prefix, term_to_i64};
use erly_symbols::Atom;

fn inspect_module(beam_bytes: &[u8]) -> Result<i64, Box<dyn std::error::Error>> {
    let parsed = ParsedBeam::parse(beam_bytes)?;
    let exports = parsed.exports()?;
    let imports = parsed.imports()?;
    let md5 = module_md5_from_chunks(&parsed.chunks());

    // Build `{ok, ExportCount, ImportCount, Md5Binary}` in Erlang ETF (version 131).
    let report = Term::Tuple(vec![
        Term::Atom(Atom::known("ok")),
        Term::Integer(exports.len() as i32),
        Term::Integer(imports.len() as i32),
        Term::Binary(md5.to_vec()),
    ]);

    let wire_bytes = encode_with_prefix(&report);
    let decoded = decode_with_prefix(&wire_bytes)?;

    let Term::Tuple(items) = &decoded else {
        return Err("expected a tuple".into());
    };
    let export_count = term_to_i64(&items[1]).ok_or("expected integer export count")?;
    Ok(export_count)
}
```

When a tool scans mixed file streams and wants a non-allocating header check for
uncompressed `FOR1`/`BEAM` containers before parsing, call
`erly_beam::probe(bytes)` (note that `probe` checks raw `FOR1` headers only,
whereas `ParsedBeam::parse` also accepts gzip-compressed `.beam` files).

### Handling ETF integers safely

Erlang's External Term Format encodes integers using three wire tags:
`Term::SmallInteger(u8)` for `0..=255`, `Term::Integer(i32)` for signed 32-bit
values, and `Term::BigInt` for wider values (or non-minimal encodings from
external tools). Use `erly_etf::term_to_i64` or `erly_etf::term_to_u64` rather
than matching only `Term::Integer(i32)` so valid `SmallInteger` and `BigInt`
inputs are handled uniformly.

### Malformed inputs return typed errors

Every parser in `erly-*` treats untrusted bytes as data: truncated buffers, bad
`FOR1`/`BEAM` magic, out-of-range atom table indices, gzip bombs (capped at
`MAX_DECOMPRESSED_BEAM_BYTES`), and malformed ETF tags return typed `BeamError`
or `DecodeError` values without panicking.

## Available crates

Thirteen of the fourteen `erly-*` crates compile as pure Rust; `erly-source`
additionally compiles C tree-sitter grammars for Erlang, Elixir, and Gleam
source files. Because `Atom`, `Pid`, `Port`, `Ref`, and `NodeName` live once in
`erly-symbols`, values decoded by `erly-beam` pass directly into `erly-etf`,
`erly-dist`, `erly-crashdump`, and `dreamvm` without conversion.

| Crate | What it handles | Primary entry points |
| --- | --- | --- |
| `erly-symbols` | Shared BEAM identities: 24-byte inline `Atom`, `Pid`, `Port`, `Ref`, `NodeName`, `Mfa`, and `phash2` | `Atom`, `Pid`, `Port`, `Ref`, `NodeName`, `Mfa` |
| `erly-etf` | Erlang External Term Format (`131`) encoder, decoder, packet framer, and streaming visitor | `Term`, `decode_with_prefix`, `encode_with_prefix`, `term_to_i64` |
| `erly-beam` | `.beam` IFF container reader and writer (`AtU8`, `Code`, `ExpT`, `ImpT`, `LitT`, `Line`, `Dbgi`) and stub synthesis | `probe`, `ParsedBeam`, `module_md5_from_chunks` |
| `erly-release` | OTP `.rel`, `.app`, `.script`/`.boot`, `RELEASES`, and release tarball inspection | `Release`, `from_rel_source_bytes`, `from_tarball_bytes` |
| `erly-syntax` | Erlang AST, Core Erlang, `-spec`/`@spec` contracts, behaviours, Elixir `Dbgi`, Gleam `.cache`, and `.beam` diffing | `dialect`, `erl_ast`, `core_erlang`, `spec`, `elixir_dbgi`, `beam_diff` |
| `erly-source` | Lossless Rowan + C tree-sitter concrete syntax trees for Erlang, Elixir, and Gleam source text | `parse`, `Language`, `ParsedSource`, `ParseError` |
| `erly-types` | Set-theoretic type checking (union, intersection, negation, subtyping, and emptiness checks) | `TypeCtx`, `IntRange`, `ops::{sup, inf, negate, is_subtype, is_empty}` |
| `erly-types-stdlib` | Type signatures for the Erlang/OTP standard library | `register_stdlib_types`, `build_signature` |
| `erly-crashdump` | Parser for OTP text `erl_crash.dump` files and DREAM CBOR snapshots | `CrashDump`, `from_bytes`, `cbor` |
| `erly-storage` | Offline readers and writers for ETS `tab2file`, DETS v9, `disk_log`, and Mnesia files | `ets`, `dets`, `disk_log`, `mnesia` |
| `erly-trace` | Codecs and file readers for BEAM trace streams, `cprof`/`eprof`/`fprof`/`msacc`, `cover`, and `instrument` | `events`, `cprof`, `eprof`, `fprof`, `cover`, `instrument` |
| `erly-epmd` | Sans-I/O codec for EPMD `ALIVE2_REQ` registration and `PORT_PLEASE2_REQ` port lookups | `RegisterRequest`, `encode_register`, `decode_register_response` |
| `erly-dist` | Sans-I/O Erlang distribution handshake and connection state machine (optional TCP, mTLS, and QUIC drivers) | `Handshake`, `Connection`, `DistMessage`, `DFlags` |
| `erly-inspect` | Read-only live BEAM node RPC inspection codecs and remote profiler or trace session helpers | `rpc_call::RpcCall`, `net_kernel`, `code`, `pg`, `global` |

## Run the example and read crate docs

Run the standalone inspector example from the repository:

```console
cd examples/14-standalone-erly-inspector
dreamvm run
dreamvm test
```

Because the crate depends only on `erly-beam`, `erly-etf`, and `erly-symbols`,
standard `cargo run` and `cargo test` run the exact same binary and unit tests.

Each `erly-*` crate documents its wire invariants, feature flags, and examples
in rustdoc:

```console
mise exec -- cargo doc --no-deps --open -p erly-symbols -p erly-etf -p erly-beam -p erly-dist
```

## What to read next

- [Features overview](../features.md): how `erly-*` fits alongside DREAM's actor,
  grain, sandbox, and polyglot capabilities.
- [`14-standalone-erly-inspector`](../../examples/14-standalone-erly-inspector/):
  runnable `.beam` and ETF audit tool.
- [Messages and terms](messages-and-terms.md): how DREAM's runtime `Encode` and
  `Decode` traits map Rust types onto in-memory BEAM heaps.
