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

### BIF list (v0.3)

- `jiffy:encode/1` -- encode an Erlang term to a JSON binary (`cost = 10`).
  Returns a `Binary` containing UTF-8 JSON bytes.
- `jiffy:decode/1` -- decode a JSON binary to an Erlang term (`cost = 10`).
  Input must be a `Binary` containing valid UTF-8 JSON. Returns an Erlang term.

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

Note on atom -> JSON string asymmetry: `decode/1` of a JSON string always
returns `Binary`, never `Atom`. Round-trips that include atoms will get Binary
back for the key. For example, `#{foo => 1}` encodes to `{"foo":1}` and
decodes to `#{<<"foo">> => 1}`. The *key type* (`Binary`, not `Atom`) matches
jiffy's default (no `atom_keys` option). The *container type* does not: real
jiffy decodes a JSON object to the EJSON tuple `{[{K,V}]}` by default, while
DREAM decodes to an Erlang map. That container divergence is documented in the
known-divergences list below and is deferred with the option matrix (jiffy's
`return_maps` option produces a map; DREAM's map default anticipates it).

### Deferred from v0.3 scope

- **`jiffy:encode/2` and `jiffy:decode/2` (option-bearing variants).** jiffy's option
  matrix is large: `encode/2` accepts `[pretty, force_utf8, use_nil, ...]`; `decode/2`
  accepts `[return_maps, dedupe_keys, ...]`. The v0.3 acceptance demonstration does not
  require any of these options. Engineering reason: adding option parsing before the option
  matrix is fully specced invites half-baked option handling that needs a rewrite when the
  full set lands. Options land in a follow-up sub-chunk once the v0.3 NIF-compat layer is
  more settled.

- **Proplist `[{K, V}, ...]` -> JSON object encoding.** Proplist detection requires
  inspecting each list element as a 2-tuple; it adds complexity and the v0.3 headline
  does not require it. Deferred to a follow-up sub-chunk.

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
| encode non-UTF-8 binary (value or key)    | `{invalid_string, Bin}`          |
| encode non-string-like map key            | `{invalid_object_member_key, Key}` |
| encode tuple / fun / pid / ref / port / resource / bignum / improper-list tail / NaN / Inf | `{invalid_ejson, Term}` |
| decode non-binary argument                | `invalid_argument`               |
| decode malformed or non-UTF-8 JSON        | `{Position, invalid_json}`       |

Position note: DREAM is `serde_json`-backed, so the decode `Position` integer is
serde_json's column, not jiffy's exact byte offset. The reason atom and the
`{Position, invalid_json}` shape are the stable contract a `try/catch` matches
on; the position value is best-effort and the oracle pins only the shape.

- **Non-UTF-8 binaries.** jiffy can force-encode non-UTF-8 bytes with `force_utf8`; that
  option is deferred with the option matrix above. Without it, a non-UTF-8 binary raises
  `error:{invalid_string, Bin}` (see the error-reasons table above).

- **Improper and cyclic lists.** BEAM terms can be improper (non-Nil tail) or cyclic (via
  `ets` or driver tricks). An improper list raises `error:{invalid_ejson, Tail}`. Cyclic
  terms are not detectable without a visited-set; out of scope.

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
  atom-as-string, binary-as-string, list, nil, map encode/decode) for both encode and
  decode; round-trip tests for symmetric cases; BigInt decode-boundary tests. Error-path
  tests assert the structured reason term (`{invalid_string, _}`,
  `{invalid_object_member_key, _}`, `{invalid_ejson, _}`, `{Pos, invalid_json}`,
  `invalid_argument`) -- not merely that an error was raised -- so a regression back to
  `badarg` or a wrong reason atom is caught. Non-ASCII / Unicode tests added in the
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
  the encode/decode entries that DREAM implements correctly. The xtask also cross-checks
  four of the documented divergences against live jiffy (object-decode shape incl.
  the empty-object case, non-binary-arg class, integer-key stringify, improper-list
  truncate) to confirm jiffy still behaves as documented. The remaining divergences
  (encode EJSON tuple, iolist input, parse-error atoms, BigInt iodata, `{json, _}`
  splice) are documented but not yet spot-checked. Skips gracefully when git or cc
  is unavailable.
- **Known divergences from real jiffy.** This list is the durable record for the
  jiffy option-matrix / EJSON-surface sub-chunk (which is `grow`-scoped for v0.6,
  per the roadmap). Every divergence below is *loud* -- DREAM raises a structured
  error or returns an additive shape; none is a silent wrong answer. They are
  deferred together because piecemeal option/EJSON handling ahead of the full
  matrix invites a rewrite (see the Deferred-from-scope note above):
  1. JSON object decode: real jiffy -> `{[{K,V}]}` (EJSON); DREAM -> Erlang map
     (DREAM's map default anticipates jiffy's `return_maps` option).
  2. JSON object / proplist encode: real jiffy accepts the EJSON tuple
     `{[{K,V}]}`; DREAM accepts only maps and raises `{invalid_ejson, _}` for the
     tuple form (the symmetric counterpart of #1; proplist-encode is deferred).
  3. Non-binary decode arg: real jiffy -> `error:function_clause`; DREAM ->
     `error:invalid_argument`.
  4. Decode input type: real jiffy accepts `iolist() | binary()` (normalised via
     `iolist_to_binary/1`); DREAM accepts only `Binary`.
  5. Parse-error atoms: real jiffy distinguishes `invalid_literal`,
     `invalid_string`, and `{range, Value}` (huge exponents); DREAM collapses all
     malformed-JSON faults to `{Pos, invalid_json}`.
  6. Integer/float map key encode: real jiffy stringifies the key; DREAM raises
     `{invalid_object_member_key, Key}`.
  7. Improper list encode: real jiffy truncates at the improper tail; DREAM raises
     `{invalid_ejson, Tail}`.
  8. BigInt encode: real jiffy -> `[<<"N">>]` (decimal iodata); DREAM raises
     `{invalid_ejson, BigInt}`.
  9. Pre-encoded `{json, IoData}` splice: real jiffy splices the bytes through;
     DREAM raises `{invalid_ejson, _}` (no option surface yet).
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
- `serde_json` (workspace dep). JSON encode/decode backend.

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
