# dreamvm-loader fuzz harness

## Purpose

Enforces the loader-tier guarantee in the
[resilience guide](../../../docs/stewardship/resilience.md):

> A malformed `.beam` file produces `Err(LoaderError::...)`, not a panic.
> The caller decides whether to abort, log, or surface the error.

Any input that causes `parse_beam` to panic rather than return `Err` is a
loader bug. This target makes those failures reproducible.

## Entry point

`dreamvm_loader::parse_beam(bytes: &[u8]) -> Result<ModuleRepr, LoaderError>`

The fuzz target calls this function on arbitrary byte inputs and treats any
Rust panic (i.e. any non-zero exit from the fuzzer child process) as a
finding.

## Corpus

`corpus/load_bytes/` contains two well-formed `.beam` files from
`crates/dreamvm-test-fixtures/` as seed inputs. The fuzzer mutates these to
generate coverage-guided variants. On a first run, libFuzzer will
also generate random mutations automatically.

## Running

cargo-fuzz requires nightly Rust. This crate is excluded from the main
workspace (`[workspace] exclude` in the root `Cargo.toml`) to prevent
`cargo build --workspace` on stable from attempting to compile it.

```bash
# From the repo root:
cargo +nightly fuzz run --fuzz-dir crates/dreamvm-loader/fuzz load_bytes
```

Or from `crates/dreamvm-loader/fuzz/`:

```bash
cargo +nightly fuzz run load_bytes
```

To list all fuzz targets from the repo root:

```bash
cargo +nightly fuzz list --fuzz-dir crates/dreamvm-loader/fuzz
```

To minimise a crashing input found by the fuzzer, from the repo root:

```bash
cargo +nightly fuzz tmin --fuzz-dir crates/dreamvm-loader/fuzz load_bytes <path-to-artifact>
```

## Adding corpus entries

Drop any valid `.beam` file into `corpus/load_bytes/`. The more structurally
diverse the seeds, the better the coverage-guided fuzzer performs. Fixtures
from `crates/dreamvm-test-fixtures/fixtures/` are good candidates.
