# erly-beam

Check whether a release still exports the functions its callers need.
erly-beam reads a compiled Erlang, Elixir, or Gleam module into Rust so
you can inspect it without loading or executing it in a VM.

If you use Erlang's `beam_lib`, the inputs will look familiar. The file
contains named chunks for its atoms, public functions (exports), calls
into other modules (imports), and optional debug information.

## Quick start

Add `erly-beam` to your `Cargo.toml`.

```toml
[dependencies]
erly-beam = "0.1"
```

Save this as `src/main.rs`. The
[standalone inspector example](https://github.com/erly-dreamer/dreamvm/tree/main/examples/14-standalone-erly-inspector/fixtures)
includes a compiled inventory module you can use as input.

```rust
use erly_beam::ParsedBeam;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os().nth(1).ok_or("supply a .beam path")?;
    let bytes = std::fs::read(path)?;
    let module = ParsedBeam::parse(&bytes)?;
    for export in module.exports()? {
        println!("{}/{}", export.name, export.arity);
    }
    Ok(())
}
```

Run the reader from your project directory.

```sh
cargo run -- path/to/inventory.beam
```

In the inventory module you'll find `reserve/3` alongside `new/0`. The
number after the slash is the argument count, so a release check can tell
whether a caller that passes three arguments still has an entry point.

## Inspect the chunks

- `ParsedBeam::parse` accepts a raw module and, with the default
  `deflate` feature, a gzip-wrapped module. `probe` recognizes a raw header.
- `atoms`, `imports`, and `exports` expose the module's names and function
  tables. `module_md5` computes the digest used by Erlang's `beam_lib:md5/1`.
- Enable `disasm` to decode instructions or `ez` to inspect modules
  packaged in Erlang application archives.

The container parser is pure Rust and forbids unsafe code. It takes bytes
from the caller, so the same check works on a local build or an artifact
your program has downloaded.

Licensed under `Apache-2.0`.
