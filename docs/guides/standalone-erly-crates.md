# Standalone `erly-*` crates

Does the module in your release still export `reserve/3`? You can answer that
from the compiled file, even on a machine without Erlang installed. The
`erly-*` crates let a Rust program read the artifacts that Erlang, Elixir, and
Gleam produce without linking a virtual machine.

If you usually reach for Erlang's `beam_lib`, try the same inspection on the
Rust side. The [standalone inspector](../../examples/14-standalone-erly-inspector/)
comes with a compiled inventory module and a report written by Erlang. All
you need to run it from a DREAM checkout is the project's Rust toolchain.

## Read the module and its report

From the checkout, run the inspector with its bundled fixture.

```sh
cd examples/14-standalone-erly-inspector
cargo run
```

Two lines connect the compiled module to the report.

```text
Step 1: exports available/2, module_info/0, module_info/1, new/0, reserve/3
Step 2: 131 ETF bytes, decoded equal to the original: true, size field 980 (Integer(980))
```

There's `reserve/3` in the export table. The number after the slash tells you
it takes three arguments, even though you haven't seen the Erlang source. The
second line shows that the module's size, 980 bytes, survived a trip through
External Term Format (ETF), the encoding behind Erlang's `term_to_binary/1`.

Open the example's [audit code](../../examples/14-standalone-erly-inspector/src/beam_audit.rs)
to follow the data. `ParsedBeam::parse` opens the module, and `exports()` reads
its public function names and arities. The example sorts those names, then
puts them into an Erlang tuple alongside the module name, size, and module
digest. The names are already atoms (named constants), so the ETF encoder
can use them directly.

From the same directory, compare the encoded report with the checked-in
output of Erlang's `term_to_binary/1`.

```sh
cargo test report_round_trips_and_reads_any_integer_encoding
```

The test compares every byte with `fixtures/inventory_audit.etf`, then decodes
the Erlang fixture and checks the value as well. Rust and Erlang can exchange
this report without agreeing on a separate schema for atoms or tuples.

## Use the readers in your own tool

Add the crates you need to your `Cargo.toml`.

```toml
[dependencies]
erly-beam = "0.1"
erly-etf = "0.1"
```

Suppose you only want the exports of arity three from a module. This helper
returns their names as a list that Erlang can read with `binary_to_term/1`.

```rust
use erly_beam::{BeamError, ParsedBeam};
use erly_etf::{Term, encode_with_prefix};

fn export_names(bytes: &[u8], arity: u32) -> Result<Vec<u8>, BeamError> {
    let module = ParsedBeam::parse(bytes)?;
    let names = module
        .exports()?
        .into_iter()
        .filter(|export| export.arity == arity)
        .map(|export| Term::Atom(export.name))
        .collect();
    let list = Term::List {
        elements: names,
        tail: Box::new(Term::Nil),
    };
    Ok(encode_with_prefix(&list))
}
```

For the inventory fixture, `export_names(bytes, 3)` encodes the Erlang list
`[reserve]`. In a Rust consumer, `erly_etf::decode_with_prefix` reads that
same list. When reading a number such as the size in the full report, use
`erly_etf::term_to_i64` or `term_to_u64` to accept the different integer
encodings an ETF writer can choose.

The inspector also tries a truncated module and an incomplete ETF payload.
If you adapt it to scan a directory, keep the filename alongside the
`BeamError` or `DecodeError` so a reader can find the damaged artifact.

## Choose a crate

All 15 crates are licensed under `Apache-2.0` and forbid unsafe code in
their own Rust sources. With their default features, 14 of 15 build as pure
Rust. The exception is erly-source, whose tree-sitter parser and language
grammars compile C code.

| What you're working with | Crate | Where to start |
| --- | --- | --- |
| Names, process IDs, and function identities | [erly-symbols](../../crates/erly-symbols/README.md) | `Atom`, `Pid`, `Mfa`, `NodeName` |
| Bytes from `term_to_binary/1` | [erly-etf](../../crates/erly-etf/README.md) | `Term`, `encode_with_prefix`, `decode_with_prefix` |
| Compiled modules, imports, and exports | [erly-beam](../../crates/erly-beam/README.md) | `ParsedBeam::parse`, `exports`, `module_md5` |
| PCRE2 regular expressions | [erly-pcre2](../../crates/erly-pcre2/README.md) | `Code::compile`, `MatchState::step` |
| OTP release manifests and archives | [erly-release](../../crates/erly-release/README.md) | `from_rel_source_bytes`, `from_tarball_bytes` (feature `tarball`) |
| Compiler syntax trees and type declarations | [erly-syntax](../../crates/erly-syntax/README.md) | `erl_ast`, `core_erlang`, `spec` |
| Erlang, Elixir, or Gleam source files | [erly-source](../../crates/erly-source/README.md) | `parse`, `Language`, `ParsedSource` |
| Type unions, intersections, and subtype checks | [erly-types](../../crates/erly-types/README.md) | `TypeCtx`, `ops::is_subtype` |
| OTP library type signatures | [erly-types-stdlib](../../crates/erly-types-stdlib/README.md) | `fresh_ctx`, `build_signature` |
| Erlang crash dumps and DREAM snapshots | [erly-crashdump](../../crates/erly-crashdump/README.md) | `from_bytes`, `CrashDump`, optional `cbor` |
| Offline table snapshots, logs, and databases | [erly-storage](../../crates/erly-storage/README.md) | `ets`, `disk_log`, optional `dets` and `mnesia` |
| Trace files, profiler reports, and coverage | [erly-trace](../../crates/erly-trace/README.md) | `events`, features `profilers` and `cover` |
| Looking up a node's port or registering its name | [erly-epmd](../../crates/erly-epmd/README.md) | `encode_port_please`, `RegisterRequest` |
| Communicating with a distributed Erlang node | [erly-dist](../../crates/erly-dist/README.md) | `Handshake`, `Connection`, `DistMessage` |
| Asking a live node about processes and code | [erly-inspect](../../crates/erly-inspect/README.md) | `RpcCall`, `process_info`, `code` |

To check one of your own builds, run `cargo run -- /path/to/your_module.beam`
from the [inspector directory](../../examples/14-standalone-erly-inspector/).
Look for a function your application calls and compare its arity with the
one your caller supplies.
