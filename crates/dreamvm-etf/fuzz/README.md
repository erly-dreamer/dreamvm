# dreamvm-etf fuzz harness

## Purpose

Enforces the resilience.md guarantee for the ETF format-boundary tier:

> Errors are values at format and protocol boundaries. A malformed
> external-term-format buffer produces `Err(EtfError::...)`, not a panic.
> The caller decides whether to abort, log, or surface the error.

Any input that causes `binary_to_term` to panic rather than return `Err` is a
P1 bug. This fuzz target catches those before they reach production.

## Entry point

`dreamvm_etf::binary_to_term(bytes: &[u8]) -> Result<Term, EtfError>`

Decodes a 131-prefixed OTP external-term-format buffer into a DREAM term.
The fuzz target calls this function on arbitrary byte inputs and treats any
Rust panic (i.e. any non-zero exit from the fuzzer child process) as a finding.

## Corpus

`corpus/decode_etf/` contains three well-formed ETF seed inputs:

- `small_int_42` -- `[131, 97, 42]`: SMALL_INTEGER_EXT for the integer 42.
- `atom_ok` -- `[131, 119, 2, 111, 107]`: SMALL_ATOM_UTF8_EXT for the atom `ok`.
- `nil` -- `[131, 106]`: NIL_EXT (the empty list `[]`).

The fuzzer mutates these to generate coverage-guided variants. On a first run,
libFuzzer will also generate random mutations automatically.

## Running

cargo-fuzz requires nightly Rust. This crate is excluded from the main
workspace (`[workspace] exclude` in the root `Cargo.toml`) to prevent
`cargo build --workspace` on stable from attempting to compile it.

```
# From the repo root:
cargo +nightly fuzz run decode_etf \
    -- \
    crates/dreamvm-etf/fuzz/corpus/decode_etf
```

Or from `crates/dreamvm-etf/fuzz/`:

```
cargo +nightly fuzz run decode_etf
```

To list all fuzz targets:

```
cargo +nightly fuzz list
```

To minimise a crashing input found by the fuzzer:

```
cargo +nightly fuzz tmin decode_etf <path-to-artifact>
```

## Adding corpus entries

Drop any valid ETF payload into `corpus/decode_etf/`. Well-formed bytes
produced by `erlang:term_to_binary/1` in the OTP shell are good candidates.
The more structurally diverse the seeds (atoms, binaries, tuples, lists,
maps, floats), the better the coverage-guided fuzzer performs.
