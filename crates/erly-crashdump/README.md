# erly-crashdump

When an Erlang node stops, its text crash dump may be all you have left.
erly-crashdump lets a Rust support tool read that file, extract the reason
the node stopped, and inspect its processes without starting another VM.

The first section records a *slogan*, Erlang's name for the short diagnostic
explaining the crash. The rest of the file is organized into named sections,
which you can explore once you know what you're looking for.

## Quick start

Add `erly-crashdump` to your `Cargo.toml`.

```toml
[dependencies]
erly-crashdump = "0.1"
```

Read the diagnostic from a small, complete text dump.

```rust
use erly_crashdump::from_bytes;

fn main() {
    let bytes = b"=erl_crash_dump:0.5\n\
        Wed Jan  1 00:00:00 2025\n\
        Slogan: inventory stopped\n\
        System version: Erlang/OTP 28\n\
        Atoms: 1\n\
        Calling Thread: scheduler:1\n\
        =atoms\nok\n=end\n";
    let dump = from_bytes(bytes).unwrap();
    assert_eq!(dump.header.slogan, "inventory stopped");
    assert!(!dump.is_truncated());
}
```

You now have a diagnostic you can put in an incident report. The end
marker also tells the reader that the file reached its expected end,
which matters before you draw conclusions from a missing section.

## Read or produce a report

- `probe` recognizes the text dump header. The default `reader` feature
  provides `from_bytes`, which returns a `CrashDump` borrowing your input.
- Read header and atom information directly from the parsed dump.
  `SectionIndex` lets you find sections by tag.
- Enable `cbor` for structured DREAM snapshots or `encode` to produce the
  Erlang text representation. Use `serde` for serialization of public types.

The byte reader is pure Rust, forbids unsafe code, and leaves file I/O to
its caller. Keep the original buffer while you inspect its borrowed sections.

Licensed under `Apache-2.0`.
