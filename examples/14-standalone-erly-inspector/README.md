# Inspecting .beam files and ETF payloads with erly crates

## The Everyday Problem

Teams that ship Erlang, Elixir, or Gleam services often want small tools
around their builds: a CI check that a release still exports the functions
other services call, a report of which modules a new dependency calls into, a
digest that proves two builds produced the same module, or a decoder for
`term_to_binary/1` payloads found in a queue or a log. Doing that from a shell
script usually means starting an Erlang node just to call `beam_lib`.

The `erly-*` crates are the plain Rust libraries DREAM is built on, and they
work on their own. This example reads a compiled module and an External Term
Format payload using only `erly-beam`, `erly-etf`, and `erly-symbols`, with no
virtual machine and no Erlang installation needed at run time.

## New Concepts in Plain English

- **`.beam` files and `erly-beam`.** A `.beam` file is the compiled form of
  one Erlang, Elixir, or Gleam module, much like a `.class` file for the JVM.
  It is a list of tagged chunks: the atom table, the export table, the import
  table, bytecode, and more. `ParsedBeam::parse` reads the chunks, and
  `module_md5` computes the same digest as `beam_lib:md5/1`. Rust readers can
  think of exports as a module's public functions and imports as its calls
  into other modules.
- **External Term Format and `erly-etf`.** ETF is the byte encoding Erlang
  uses for `term_to_binary/1`, distribution messages, and many file formats.
  `erly_etf::Term` is an enum with one variant per Erlang value type, and
  `encode_with_prefix` and `decode_with_prefix` convert it to and from bytes.
  ETF stores integers in different widths, so a decoded integer can be
  `SmallInteger`, `Integer`, or `BigInt`; `term_to_i64` reads any of them.
- **Shared atoms with `erly-symbols`.** An atom is a named constant such as
  `ok` or `inventory`. `erly_symbols::Atom` is the one atom type used by every
  `erly-*` crate, so names read from a `.beam` file can go straight into an
  ETF term.

## Step-by-Step Walkthrough

`dreamvm run` runs these steps in `src/main.rs` on `fixtures/inventory.beam`.

- **Step 1 - Inspect a module.** Checks the `FOR1`/`BEAM` header with
  `erly_beam::probe`, then prints the module name, size, MD5 digest, exports,
  and imports.
- **Step 2 - Round-trip an ETF report.** Builds the term
  `{module_audit, Module, SizeBytes, Md5, Exports}`, encodes it as
  `term_to_binary/1` bytes, decodes it again, and reads the size field with
  `term_to_i64`.
- **Step 3 - Reject truncated input.** Passes the first 40 bytes of the
  `.beam` file and a shortened ETF payload to the parsers. Each returns a typed
  error (`BeamError`, `DecodeError`) instead of panicking.

## File Map

| File | Role | What It Does |
| :--- | :--- | :--- |
| `src/beam_audit.rs` | **DREAM (erly-\*)** | Reads a `.beam` file into a `ModuleAudit` and turns it into an ETF report |
| `src/main.rs` | **Entrypoint & Tests** | Runs Steps 1 to 3 and checks the results against what `beam_lib` reports |
| `fixtures/inventory.erl` | **Fixture Source** | The small Erlang module that `fixtures/inventory.beam` was compiled from |
| `fixtures/inventory.beam` | **Fixture** | Compiled with `erlc +deterministic fixtures/inventory.erl` |
| `fixtures/inventory_audit.etf` | **Fixture** | The Step 2 report as written by Erlang's `term_to_binary/1`; the tests compare the Rust encoding with it byte for byte |
| `dreamvm.toml` | **Config** | Marks this directory as a pure-Rust DREAM project |
| `Cargo.toml` | **Build Manifest** | Depends only on `erly-beam`, `erly-etf`, and `erly-symbols` |

This project uses the standalone `erly-*` crates only. It links no part of the
DREAM virtual machine.

## Run and Test

```bash
cd examples/14-standalone-erly-inspector
dreamvm run
dreamvm test
cargo run
cargo test
```

`dreamvm run` prints:

```text
Step 1: looks like a BEAM file: true
Step 1: module inventory (980 bytes), md5 679cc70559d6d270fe30f4965c0f7bc5
Step 1: exports available/2, module_info/0, module_info/1, new/0, reserve/3
Step 1: imports erlang:-/2, erlang:error/1, erlang:get_module_info/1, erlang:get_module_info/2, lists:sum/1, maps:to_list/1
Step 2: 131 ETF bytes, decoded equal to the original: true, size field 980 (Integer(980))
Step 3: truncated .beam -> form size 972 exceeds actual input length 40
Step 3: truncated ETF -> input ended mid-term
```

### Try It Live

Pass any `.beam` file to inspect it instead of the fixture, for example the
`lists` module from an Erlang installation:

```bash
cargo run -- "$(erl -noshell -eval 'io:format("~s", [code:which(lists)]), halt().')"
```

Compare the digest with Erlang's own answer:

```bash
erl -noshell -eval '{ok, {M, D}} = beam_lib:md5("fixtures/inventory.beam"), io:format("~p ~s~n", [M, binary:encode_hex(D, lowercase)]), halt().'
```
