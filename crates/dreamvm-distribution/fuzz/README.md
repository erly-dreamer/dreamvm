# dreamvm-distribution fuzz harness

## Purpose

Enforces the resilience.md guarantee for the distribution wire layer:

> Bytes arriving from network peers are data, not trusted input. The
> post-handshake frame parser must return errors on any malformed input,
> never panic. A panic is a P1 bug.

Any input that causes `Connection::feed_bytes` to panic rather than return
a `DistEvent::BadFrame` or simply emit no events is a finding.

## Entry point

`erly_erldist::Connection::feed_bytes(bytes: &[u8]) -> Vec<DistEvent>`

The fuzz target constructs a minimal post-handshake `Connection` via the
public `Connection::establish` constructor (DFlags::default, creation=1 for
both sides) and feeds arbitrary bytes into it. The pass-through (`'p'`) framing
path is exercised; the atom-cache (`'D'`) and fragment (`'E'`/`'F'`) paths are
reachable from the same call depending on the leading byte of each frame.

This exercises:
- 4-byte length prefix parsing and the `MAX_FRAME_LEN` cap
- Passthrough (`'p'`) frame decoding -- all DOP opcodes (LINK, SEND, EXIT,
  REG_SEND, MONITOR_P, UNLINK_ID, SPAWN_REQUEST, etc.)
- Atom-cache (`131 'D'`) frame decoding -- distribution header + cache-ref
  resolution
- Fragment frame (`131 'E'`/`'F'`) handling and reassembly
- Embedded ETF control tuple and payload term decoding

Wire-format references:
- `erts/doc/guides/erl_dist_protocol.md` -- OTP distribution wire spec
- `erts/emulator/beam/dist.h`             -- enum dop opcode values
- `erts/emulator/beam/external.h`         -- ETF tag bytes

## Corpus

`corpus/decode_frame/` contains two well-formed DOP frames as seed inputs:

- `link_dop.bin` -- a `DOP_LINK` (op 1) passthrough frame:
  `{1, <a.1.0.1>, <b.2.0.1>}`, no payload. Wire: 4-byte prefix + `'p'` +
  `131` + SMALL_TUPLE(3) + SmallInt(1) + NEW_PID_EXT x2.
- `send_dop.bin` -- a `DOP_SEND` (op 2) passthrough frame:
  `{2, '', <a.1.0.1>}` + payload `[]`. Wire: 4-byte prefix + `'p'` +
  `131` + SMALL_TUPLE(3) + SmallInt(2) + SMALL_ATOM_UTF8_EXT("") +
  NEW_PID_EXT + `131` + NIL_EXT.

The fuzzer mutates these to generate coverage-guided variants. On a first
run, libFuzzer also generates random mutations automatically.

## Running

cargo-fuzz requires nightly Rust. This crate is excluded from the main
workspace (`[workspace] exclude` in the root `Cargo.toml`) to prevent
`cargo build --workspace` on stable from attempting to compile it.

```
# From the repo root:
cargo +nightly fuzz run decode_frame \
    -- \
    crates/dreamvm-distribution/fuzz/corpus/decode_frame
```

Or from `crates/dreamvm-distribution/fuzz/`:

```
cargo +nightly fuzz run decode_frame
```

To list all fuzz targets:

```
cargo +nightly fuzz list
```

To minimise a crashing input found by the fuzzer:

```
cargo +nightly fuzz tmin decode_frame <path-to-artifact>
```

## Adding corpus entries

Drop any raw distribution frame bytes (4-byte length prefix + body) into
`corpus/decode_frame/`. Well-formed frames from a live OTP node capture or
from the `erly-erldist` integration tests are good candidates. The more
structurally diverse the seeds, the better the coverage-guided fuzzer performs.
