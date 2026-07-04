# dreamvm-bif-jiffy

Status: ready
Milestone: v0.3 (B5); post-v0.4 audit (structured error reasons, encode/boundary
  oracle entries, oracle reason-checking asserts)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

A DREAM NIF reimplementation of the `jiffy` JSON library (https://github.com/davisp/jiffy).
Provides `jiffy:encode/1` and `jiffy:decode/1` as `#[bif]`-annotated Rust functions backed
by `serde_json`. Demonstrates the nested-term-construction NIF pattern: Erlang terms flow
in, a JSON string comes out (encode), or a JSON string flows in and an Erlang term tree
comes out (decode).

This is a pure data-conversion NIF; it does not perform I/O, does not need process context,
and carries no side effects. Errors raise structured jiffy-faithful reasons (see the error
shapes below), matching the inner reason terms jiffy's wrapper raises -- never a bare `badarg`.

## Scope

### BIF list

- `jiffy:encode/1` -- encode an Erlang term to a JSON binary (`cost = 10`).
  Returns a `Binary` containing UTF-8 JSON bytes.
- `jiffy:encode/2` -- as `encode/1`, under an option proplist (`cost = 10`):
  `uescape`, `pretty`, `force_utf8`, `use_nil`, `escape_forward_slashes`,
  `{bytes_per_red, N}`, `{bytes_per_iter, N}`. Unknown option -> `error:badarg`.
- `jiffy:decode/1` -- decode a JSON `iolist() | binary()` to an Erlang term
  (`cost = 10`). A JSON object decodes to the EJSON tuple `{[{K, V}, ...]}` by
  default (document order + duplicate keys preserved), matching jiffy.
- `jiffy:decode/2` -- as `decode/1`, under an option proplist (`cost = 10`):
  `return_maps`, `use_nil`, `{null_term, T}`, `return_trailer`, `dedupe_keys`,
  `copy_strings`, `{bytes_per_red, N}`, `{bytes_per_iter, N}`. Unknown option ->
  `error:badarg`.

The arity-2 option semantics and every divergence below are verified against
the pinned jiffy 2.0.1 NIF (built from source and driven via escript).

### Term-JSON mapping

| Erlang term                     | JSON                              |
|---------------------------------|-----------------------------------|
| `integer` (Int or BigInt)       | number (integer); BigInt -> `{invalid_ejson, BigInt}` on encode |
| `float`                         | number (float, via serde_json)    |
| `atom 'true'`                   | `true`                            |
| `atom 'false'`                  | `false`                           |
| `atom 'null'`                   | `null`                            |
| other `atom`                    | JSON string (atom name as UTF-8)  |
| `binary` (UTF-8)                | JSON string                       |
| proper list `[T1, T2, ...]`     | JSON array                        |
| `[]` (nil)                      | JSON array `[]`                   |
| `map` (Binary or Atom keys)     | JSON object                       |

Note on atom -> JSON string asymmetry: decoding a JSON string always returns
`Binary`, never `Atom`. Round-trips that include atom keys get Binary back. For
example, `#{foo => 1}` encodes to `{"foo":1}` and decodes (with `return_maps`)
to `#{<<"foo">> => 1}`. The key type (`Binary`, not `Atom`) matches jiffy's
default (jiffy 2.0.1 has no atom-keys option). The container type matches too:
by default a JSON object decodes to the EJSON tuple `{[{K, V}, ...]}` (as
jiffy), and `return_maps` produces a map.

### Landed: the arity-2 option matrix + EJSON surface (v0.7)

`jiffy:encode/2` and `jiffy:decode/2` and the full EJSON surface landed as the
v0.7 jiffy gap-closure. The implementation walks the term directly for encode
(a bespoke writer in `encode.rs`) and parses into an order/duplicate-preserving
AST for decode (`decode.rs`), so it reproduces jiffy's EJSON object form,
lenient encode, and byte-exact `pretty` / `uescape` / `escape_forward_slashes`
output. See the divergence closures below.

- **JSON integers beyond i64 range (bignum).** RESOLVED at v0.4 P2
  (post-mortem #C cross-ref). Out-of-i64-range integer JSON tokens now decode to
  `Repr::BigInt` instead of silently falling back to `Float(f64)`. Uses
  `serde_json`'s `arbitrary_precision` feature to preserve the exact decimal
  representation before parsing with `num_bigint::BigInt::from_str`. Fractional
  numbers (containing `.` or `e`/`E`) still decode to Float. Encoding a BigInt
  back to JSON raises `error:{invalid_ejson, BigInt}` (safe default; real jiffy
  emits the decimal as iodata -- a documented divergence below, deferred with the
  jiffy option matrix).

### Error reasons (v0.4)

jiffy's Erlang wrapper (`src/jiffy.erl`) unwraps the `{error, Reason}` tuple the
C NIF returns and raises `error(Reason)` -- so pure-BEAM code doing
`try jiffy:encode(X) catch error:{invalid_string, _} -> ...` matches the inner
reason term, never `badarg`. DREAM matches these shapes (verified against
davisp/jiffy `c_src/encoder.c` and `c_src/decoder.c`):

| Failure                                   | DREAM reason term                |
|-------------------------------------------|----------------------------------|
| encode non-UTF-8 binary (value or key), no `force_utf8` | `{invalid_string, Bin}` |
| encode EJSON object member not a tuple    | `{invalid_object_member, Item}`  |
| encode EJSON object member wrong arity     | `{invalid_object_member_arity, Item}` |
| encode non-stringifiable object key       | `{invalid_object_member_key, Key}` |
| encode arbitrary tuple / fun / pid / ref / port / resource | `{invalid_ejson, Term}` |
| decode non-iodata argument                | `function_clause`                |
| decode unrecognised option                | `badarg`                         |
| decode big-double overflow (`1e400`)      | `{range, Bin}`                   |
| decode empty / truncated input            | `{Position, truncated_json}`     |
| decode trailing data (no `return_trailer`) | `{Position, invalid_trailing_data}` |
| decode other malformed JSON               | `{Position, invalid_json}`       |

Bignums, integer/float object keys, and improper lists are handled leniently on
encode (decimal digits, stringified keys, truncation) -- matching jiffy -- not
raised.

Residual best-effort notes: DREAM is `serde_json`-backed, so the decode
`Position` is serde's column (equals jiffy's byte offset for single-line ASCII),
and DREAM cannot reproduce jiffy's full malformed-JSON atom taxonomy
(`invalid_literal` / `invalid_string` / `invalid_number`) -- it determines
`truncated_json` and `invalid_trailing_data` and otherwise reports
`invalid_json`. The `{Position, Atom}` shape is the stable `try/catch` contract.

- **Non-UTF-8 binaries.** Without `force_utf8` a non-UTF-8 binary raises
  `error:{invalid_string, Bin}`; with `force_utf8` the broken bytes are repaired
  via lossy U+FFFD replacement (`String::from_utf8_lossy`).

- **Improper and cyclic lists.** An improper list is truncated at the improper
  tail on encode (jiffy behaviour). Cyclic terms are not detectable without a
  visited-set; out of scope.

## Out of scope

### Out of domain

- **`#[bif]` proc-macro itself.** Lives in `dreamvm-bif-macro`. This crate owns the BIF
  bodies and wiring; the macro is a separate proc-macro crate.
- **BIFs from other modules.** `erlang:`, `lists:`, `maps:`, etc. each live in their own
  crates. This crate is `jiffy:` only.
- **Full jiffy NIF ABI.** jiffy as a C NIF links into the OTP VM at the shared-library
  level. DREAM provides an equivalent Rust implementation behind the same MFA surface;
  the C NIF loading machinery is not in scope.

## Test strategy

- **Unit tests** (in `src/lib.rs`): mapping-rule tests (integer, float, true/false/null,
  atom-as-string, binary-as-string, list, nil, EJSON object encode/decode) for both encode
  and decode; round-trip tests for symmetric cases; BigInt decode-boundary tests; and the
  full arity-2 option matrix (`return_maps`, `use_nil` / `{null_term, T}`, `return_trailer`,
  `dedupe_keys`, `copy_strings`, `pretty`, `uescape`, `force_utf8`,
  `escape_forward_slashes`, `{bytes_per_*, N}`, unknown-option `badarg`) with every
  expected value oracle-verified against jiffy 2.0.1. Error-path tests assert the
  structured reason term (`{invalid_string, _}`, `{invalid_object_member_key, _}`,
  `{invalid_object_member[_arity], _}`, `{invalid_ejson, _}`, `function_clause`,
  `{Pos, truncated_json}`, `{Pos, invalid_trailing_data}`, `{range, _}`) -- not merely
  that an error was raised -- so a regression back to `badarg` or a wrong reason atom is
  caught. Non-ASCII / Unicode tests added in the
  jiffy+OTP-json coverage pass: `decode_non_ascii_utf8_string`,
  `decode_unicode_escape_sequence`, `decode_emoji_utf8`, `encode_non_ascii_binary_as_string`,
  `round_trip_non_ascii_binary` -- these pin that serde_json passes UTF-8 bytes through
  verbatim on encode and resolves `\uXXXX` escapes to UTF-8 on decode, matching jiffy's
  defaults (probed against OTP 29 `json:decode/1` for shape confirmation).
- **Differential oracle**: hand-curated entries in `tests/oracles/jiffy_oracle.toml`.
  Coverage: all `encode/1` and `decode/1` mapping rules; number boundaries (`0`, `1.0`
  stays Float, `-0.0`, `1e10`, i64 max/min stay Int, one-past-i64-max -> BigInt, negative
  integer decode); the encode/decode error paths, each pinning the exception class
  (`error`) and -- where deterministic -- the reason term; and two non-ASCII entries
  (`encode_non_ascii_utf8_binary`, `decode_unicode_escape_u00e9`) added in the coverage
  pass. The oracle harness in `tests/oracle.rs` asserts the class and reason, not merely
  that an error occurred. The harness now also supports the `binary_bytes:N.M...` notation
  for decode expected-value entries where the binary contains non-ASCII bytes.
- **Oracle spot-check**: `gen-jiffy-oracle` xtask in `crates/xtask/src/oracle/jiffy.rs`
  builds jiffy from source (git clone + cc, depth-1 from davisp/jiffy) and spot-checks
  the encode/decode entries. Skips gracefully when git or cc is unavailable.
- **Closed divergences (v0.7 arity-2 landing).** The v0.7 gap-closure implemented
  the arity-2 option matrix and the EJSON surface, closing the divergences that
  were previously documented here. All are verified against the pinned jiffy
  2.0.1 NIF (built from source, driven via escript):
  1. JSON object decode -> `{[{K, V}, ...]}` (EJSON, document order + duplicate
     keys) by default; `return_maps` produces a map. CLOSED.
  2. EJSON object encode: `{[{K, V}, ...]}` (and `{[]}` -> `{}`) accepted. CLOSED.
  3. Non-iodata decode arg -> `error:function_clause`. CLOSED.
  4. Decode input accepts `iolist() | binary()` (via `iolist_to_binary/1`). CLOSED.
  6. Integer / float object keys stringify on encode. CLOSED.
  7. Improper list encode truncates at the improper tail. CLOSED.
  8. Bignum encode -> decimal digits. CLOSED.
  9. Pre-encoded `{json, IoData}` splice -> bytes spliced verbatim. CLOSED.
- **Residual divergences (best-effort, documented).**
  5. Malformed-JSON atom taxonomy: DREAM (serde_json-backed) determines
     `truncated_json` (EOF) and `invalid_trailing_data`, and otherwise reports
     `invalid_json`; it does not reproduce jiffy's `invalid_literal` /
     `invalid_string` / `invalid_number` split, which would require replacing
     serde's parser. The `{Pos, Atom}` shape matches; position and the `{range,
     Bin}` source bytes are best-effort (serde normalises, e.g. `1e+400`).
  10. Float formatting goes through serde_json (ryu); jiffy's own ryu differs on
     some values (`1.0e10` vs `10000000000.0`, `-0.0` vs `0.0`). Both are valid
     JSON for the same number.
- All oracle entries are verified in `tests/oracle.rs`.

## Performance budget

- **Workload**: encode/decode of typical JSON payloads (config blobs, API
  request/response bodies) flowing through `jiffy:encode/1` and `jiffy:decode/1`.
- **Budget**: the parse/serialise work delegates to `serde_json`, which carries
  its own optimised implementation; DREAM adds only term marshalling
  (`serde_json::Value` <-> `Term`) around it. Reduction cost is a fixed flat
  baseline (`ENCODE_COST` / `DECODE_COST` = 10), not proportional to input size.
  A `len(arg0)`-proportional cost DSL expression for large inputs is deferred to
  a perf-bar measurement, since flat costs under-charge large payloads relative
  to C jiffy's per-byte work; this matters only once a realistic-N benchmark
  shows the under-charge perturbs scheduling fairness.
- **Benchmarks**: no jiffy-specific criterion harness yet; the residual is a
  perf-bar item shared with the rest of the BIF surface.

## Runtime stance

Sans-io. Pure function calls; no I/O, no async, no `tokio`. Per ADR 0002.

## Dependencies

- `dreamvm-term` (workspace dep). `Term`, `Repr`.
- `dreamvm-error` (workspace dep). `Exception`.
- `dreamvm-bif-macro` (workspace dep). `#[bif]` attribute.
- `dreamvm-bif-traits` (workspace dep). `SchedulingPolicy`, `BifProcess`.
- `serde_json` (workspace dep). JSON parser (`arbitrary_precision` for exact
  bignum tokens). Encode uses a bespoke term-walking writer, not `serde_json`.
- `serde` (workspace dep). The order/duplicate-preserving decode AST (`JVal`)
  implements `serde::de::Deserialize` by hand.

Does not depend on `dreamvm-interp`; the dependency flows the other way. Layer 6;
same-layer DAGs are allowed (per ADR 0001).

## Definition of done (v0.3 B5)

- `jiffy:encode/1` and `jiffy:decode/1` implemented via `#[bif]`.
- All term-JSON mapping rules exercised by unit tests, including structured
  error-reason assertions for every encode/decode failure path.
- Differential oracle for hand-curated values committed under
  `crates/dreamvm-bif-jiffy/tests/oracles/jiffy_oracle.toml`; `tests/oracle.rs`
  asserts DREAM's BIF output (value, exception class, and reason term) matches
  every entry.
- All five preflight gates green: `cargo fmt --check --all`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `cargo build --workspace`, `cargo test --workspace`,
  `cargo xtask check-layers`.
- Scope doc at `Status: ready`.

## Open questions

### v0.3 post-mortem follow-ups (v0.4 pickup)

Items surfaced during the v0.3 buildout that don't block v0.3
release but need v0.4 attention.

- **`serde_json` number-handling divergence from Erlang on edge
  cases** (post-mortem U). RESOLVED at v0.4. With the
  `arbitrary_precision` feature, `serde_json` classifies int-vs-float
  by the source token (`.`/`e` present -> float, else integer),
  matching jiffy's parse-time distinction. Verified by oracle entries:
  `decode("1.0")` -> `Float(1.0)`, `decode("0")` -> `Int(0)`,
  `decode("-0.0")` -> `Float(-0.0)`, `decode("1e10")` -> `Float(1.0e10)`,
  i64 max/min stay `Int`, and one-past-i64-max decodes to exact `BigInt`
  (no silent f64 fallback). No parse-path fork was needed.

- **Non-ASCII / Unicode behavior**. CONFIRMED CORRECT in the jiffy+OTP-json
  coverage pass. serde_json handles UTF-8 natively at the `String` / `Vec<u8>`
  boundary; DREAM's term marshalling passes bytes through without modification.
  Probed and pinned: UTF-8 multibyte sequences (2-byte, 4-byte emoji), JSON
  `\uXXXX` escape resolution to UTF-8 bytes, and the round-trip property.
  Results match OTP 29 `json:decode/1` shape (the two implementations agree
  on the UTF-8 Binary output for both raw-UTF-8 and escape-notation inputs).

- **OTP `json` module (OTP 27+) is out of this crate's scope.** The stdlib
  sweep flagged "json:decode non-ASCII may block on bit-level repr" as a
  concern for DREAM's binary-pattern-matching substrate. This is NOT a
  `dreamvm-bif-jiffy` issue: the OTP `json` module is pure Erlang
  (`stdlib/src/json.erl`) and runs through DREAM's interpreter as a loaded
  `.beam` file, not as a BIF. Its correctness depends on DREAM's bit-syntax
  (binary pattern matching) interpreter, not on this crate. Probed OTP 29
  `json:decode/1` directly: non-ASCII inputs including `"café"`, `"\\u00e9"`,
  Chinese characters, and emoji all return the correct UTF-8 Binary. If DREAM's
  bit-syntax interpreter has a gap that blocks `json:decode/1` on non-ASCII,
  the symptom would show in the `dreamvm-interp` / bin-match tests, not here.
  This item is routed to the bit-syntax interpreter test coverage backlog.
