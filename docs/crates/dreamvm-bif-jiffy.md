# dreamvm-bif-jiffy

Status: not started
Milestone: v0.3
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

DREAM's implementation of the `jiffy` NIF: a JSON codec for Erlang terms.
Implements `jiffy:encode/1` (Erlang `Term` -> JSON binary) and `jiffy:decode/1`
(JSON binary -> Erlang `Term`) via `serde_json`. Phoenix applications commonly
depend on `jiffy` (or `jason`) for JSON serialization; providing a DREAM-native
implementation avoids the NIF loading path for this high-value library.

### Design background

The `jiffy` NIF (`src/jiffy.erl`, `c_src/jiffy.c`) is a popular Erlang JSON
library. Its term representation maps as follows: Erlang binary -> JSON string;
integer -> JSON number; float -> JSON number; atom `true`/`false`/`null` -> JSON
boolean/null; list -> JSON array; `{[{K,V}...]}` (the jiffy "EJSON" object wrapper)
-> JSON object; map -> JSON object. DREAM's implementation uses `serde_json` for
the JSON layer and converts between `Term` and `serde_json::Value` in the BIF
implementation. The EJSON wrapper convention is preserved for compatibility with
existing jiffy-dependent code.

## Scope

- `jiffy:encode/1` -- encodes a jiffy-compatible `Term` to a JSON binary.
- `jiffy:decode/1` -- decodes a JSON binary to a jiffy-compatible `Term`.
- `jiffy:decode/2` -- with options (e.g., `return_maps` to return maps instead
  of EJSON tuples).
- EJSON object wrapper convention: `{[{K, V}]}` for JSON objects.
- `return_maps` option: return `Term::Map` instead of EJSON wrapper.
- BEAM-faithful `{error, Reason}` on decode failure.
- Differential oracle entries (ADR 0008; JSON output is deterministic for
  given input).

## Out of scope

### Out of domain

- **`jason` (the Elixir JSON library).** `jason` is compiled Elixir; if Phoenix
  uses `jason` at the Elixir level, it runs as standard bytecode in the interpreter.
  This crate targets the `jiffy` NIF specifically.
- **Streaming JSON parsing.** `jiffy` itself does not expose a streaming API at
  the BIF level.

### Deferred (with engineering reason)

- **Full jiffy options surface.** `jiffy` supports many encode/decode options
  (pretty-print, `force_utf8`, `use_nil`, `null_term`, etc.). v0.3 implements
  `return_maps` and the bare encode/decode. Remaining options defer to v0.4.
  Engineering reason: implement what Phoenix requires; add options when a consumer
  exercises them.

## Definition of done

- [ ] `jiffy:encode/1`, `jiffy:decode/1`, `jiffy:decode/2` (with `return_maps`)
      implemented and passing oracle.
- [ ] EJSON object wrapper convention preserved.
- [ ] BEAM-faithful error on malformed JSON.
- [ ] Scope doc at `Status: ready` with release-readiness checklist clean.
- [ ] All workspace gates green.
- [ ] Oracle entries committed.

## Performance budget

- **Encode (1KB `Term`)**: within 2x of the C `jiffy` NIF on equivalent input.
- **Decode (1KB JSON)**: within 2x of the C `jiffy` NIF.
- **Benchmarks**: criterion harness at B-chunk; baseline vs. compiled `jiffy` NIF
  output under OTP (for reference, not a gate).

## Test strategy

- **Differential oracle**: encode/decode round-trip against pinned OTP + jiffy.
  DREAM's jiffy output must match byte-for-byte on deterministic inputs.
- **Constructed-input tests**: malformed JSON decode; Unicode handling; nested
  structures; integer vs. float disambiguation.
- **Real fixtures**: Phoenix JSON serialization paths via `.beam` files.

## Runtime stance

Sans-io. Pure data transformation. No async, no I/O. Layer-6 crate per ADR 0002.

## Dependencies (v0.3)

- `dreamvm-term` (path dep) -- `Term` including `Term::Map` and binary.
- `dreamvm-bif-traits` (path dep) -- `BifTable` + `#[bif]` dispatch.
- `dreamvm-bif-macro` (proc-macro, compile-time only) -- `#[bif]` attribute.
- `serde_json` (workspace dep, `"1"`) -- JSON parsing and serialization.

## Open questions

- `jiffy` uses `return_maps` to produce Erlang maps; DREAM needs `Term::Map`
  support in the term representation. Confirm `dreamvm-term` has `Term::Map`
  before starting the B-chunk.
- How should float precision be handled? `jiffy` by default produces
  float-precision-dependent output; `serde_json` may differ. Verify round-trip
  fidelity against pinned OTP at B-chunk start.
