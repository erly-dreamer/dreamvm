# erly-storage

A copy of an Erlang table can tell you which keys survived a restart.
With erly-storage your Rust tool can open that snapshot, inspect the table
metadata, and read its objects without starting a VM or restoring the table.

Erlang Term Storage (ETS) writes a snapshot as a sequence of terms in a
`disk_log`. You can also use the underlying log reader on its own.

## Quick start

Add `erly-storage` to your `Cargo.toml`.

```toml
[dependencies]
erly-storage = "0.1"
```

Write one log entry in memory and read back its value.

```rust
use erly_storage::disk_log::{Term, encode_halt_log, parse_segment};

fn main() {
    let forty_two = [131, 97, 42]; // Erlang's term_to_binary(42).
    let bytes = encode_halt_log([forty_two]).unwrap();
    let segment = parse_segment(&bytes).unwrap();
    let mut entries = segment.entries();

    assert_eq!(
        entries.next().unwrap().unwrap().term,
        Term::SmallInteger(42)
    );
    assert!(entries.next().is_none());
}
```

The reader found the boundary of the entry and decoded its Erlang integer.
An ETS file uses this same framing, with a table header before the objects.

## Choose a file format

- `ets` (default) reads and writes `ets:tab2file` snapshots. Start with
  `ets::open` for a file or `ets::parse` if you already have the bytes.
- `disk_log` parses segments and writes halt logs. The Cargo feature is
  `disk-log`, which the default `ets` feature includes.
- Enable `dets` to read disk-backed Erlang tables in the DETS v9 format.
- Enable `mnesia` to open an offline Mnesia database directory and inspect
  its schema, tables, and log files.

The byte codecs are pure Rust and forbid unsafe code. File helpers such as
`ets::open` perform synchronous I/O, so a backup scanner can choose where
it reads the file and pass the contents to the parser.

Licensed under `Apache-2.0`.
