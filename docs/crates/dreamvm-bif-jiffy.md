# dreamvm-bif-jiffy

Status: ready
Milestone: v0.3 (B5)
Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

A DREAM NIF reimplementation of the `jiffy` JSON library (https://github.com/davisp/jiffy).
Provides `jiffy:encode/1` and `jiffy:decode/1` as `#[bif]`-annotated Rust functions backed
by `serde_json`. Demonstrates the nested-term-construction NIF pattern: Erlang terms flow
in, a JSON string comes out (encode), or a JSON string flows in and an Erlang term tree
comes out (decode).

This is a pure data-conversion NIF; it does not perform I/O, does not need process context,
and carries no side effects. Errors (malformed JSON on decode, un-encodable types on encode)
raise `error:badarg` matching jiffy's own convention.

## Scope

### BIF list (v0.3)

- `jiffy:encode/1` -- encode an Erlang term to a JSON binary (`cost = 10`).
  Returns a `Binary` containing UTF-8 JSON bytes.
- `jiffy:decode/1` -- decode a JSON binary to an Erlang term (`cost = 10`).
  Input must be a `Binary` containing valid UTF-8 JSON. Returns an Erlang term.

### Term-JSON mapping

| Erlang term                     | JSON                              |
|---------------------------------|-----------------------------------|
| `integer` (Int or BigInt)       | number (integer); BigInt -> badarg on encode |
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
decodes to `#{<<"foo">> => 1}`. This matches jiffy's default behaviour (without
the `atom_keys` option, which is deferred with the option matrix).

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
  back to JSON raises `badarg` (safe default; string-encoding option deferred with
  the jiffy option matrix).

- **Tuple error reasons.** jiffy raises `{error, {Reason, Detail}}` tuples for structured
  errors (e.g. `{error, {invalid_json, <<>>}}`). DREAM raises plain `badarg` at v0.3.
  Engineering reason: v0.3 simplification; tuple error reasons land in a v0.4 sub-chunk
  when error-classification consumers (e.g. Phoenix's JSON pipeline) exercise the
  distinction.

- **Non-UTF-8 binaries.** jiffy can force-encode non-UTF-8 bytes with `force_utf8`; that
  option is deferred with the option matrix above. v0.3 raises `badarg` on non-UTF-8 input
  binaries and on binaries that cannot be validated as UTF-8 JSON input.

- **Improper and cyclic lists.** BEAM terms can be improper (non-Nil tail) or cyclic (via
  `ets` or driver tricks). v0.3 raises `badarg` on improper lists, matching jiffy's
  behaviour. Cyclic terms are not detectable without a visited-set; out of scope.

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

- **Unit tests** (in `src/lib.rs`): 35 tests covering each mapping rule (integer, float,
  true/false/null, atom-as-string, binary-as-string, list, nil, map encode/decode) for
  both encode and decode. Round-trip tests for symmetric cases. Error path tests for
  invalid JSON and un-encodable types (integer map key, improper list, non-UTF-8 binary,
  non-binary decode arg). Map-specific: empty map encode/decode, binary-key map, atom-key
  map, atom-key-becomes-binary round-trip.
- **Differential oracle**: 22 hand-curated entries in `tests/oracles/jiffy_oracle.toml`.
  Coverage: all `encode/1` mapping rules (integer, negative integer, true, false, null,
  empty list, float, atom-as-string, binary-as-string, list of integers, empty map,
  map with binary key), and all `decode/1` mapping rules (integer, true, false, null,
  float, string-to-binary, JSON object to map, empty object to empty map), plus 2 error
  cases (invalid JSON, non-binary argument).
- **Oracle gap**: `gen-jiffy-oracle` xtask spot-check is deferred to v0.4. jiffy is a
  community NIF, not OTP-bundled; generating the oracle against a real jiffy install
  requires building jiffy as part of the OTP toolchain (via rebar3 or mix), which is
  out of scope for v0.3. The hand-curated oracle covers the full v0.3 BIF surface
  (encode/1 and decode/1); the xtask live-oracle pattern would only add CI reproducibility
  confirmation, not new functional coverage.
- All oracle entries are verified in `tests/oracle.rs`.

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
- All term-JSON mapping rules exercised by unit tests (35 test cases: 27 original
  + 8 map-specific).
- Differential oracle for hand-curated values committed under
  `crates/dreamvm-bif-jiffy/tests/oracles/jiffy_oracle.toml` (22 entries);
  `tests/oracle.rs` asserts DREAM's BIF output matches every entry.
- All five preflight gates green: `cargo fmt --check --all`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `cargo build --workspace`, `cargo test --workspace`,
  `cargo xtask check-layers`.
- Scope doc at `Status: ready`.

## Open questions

### v0.3 post-mortem follow-ups (v0.4 pickup)

Items surfaced during the v0.3 buildout that don't block v0.3
release but need v0.4 attention.

- **`serde_json` number-handling divergence from Erlang on edge
  cases** (post-mortem U). `serde_json::Value::Number` doesn't
  distinguish int-vs-float at parse-time the way Erlang does.
  `jiffy:decode("1.0")` in DREAM could return `1` (Repr::Int)
  where OTP returns `1.0` (Repr::Float). Untested at the edge.
  v0.4 fix: add oracle entries exercising `1` vs `1.0`, `1.0e10`
  vs `10000000000`, negative zero, and the i64-overflow path
  (currently silently lossy to f64). If divergence is real, fork
  the parse path to preserve Erlang's int-when-no-decimal rule.
