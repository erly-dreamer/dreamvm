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
  `badarg` or a wrong reason atom is caught.
- **Differential oracle**: hand-curated entries in `tests/oracles/jiffy_oracle.toml`.
  Coverage: all `encode/1` and `decode/1` mapping rules; number boundaries (`0`, `1.0`
  stays Float, `-0.0`, `1e10`, i64 max/min stay Int, one-past-i64-max -> BigInt, negative
  integer decode); and the encode/decode error paths, each pinning the exception class
  (`error`) and -- where deterministic -- the reason term. The oracle harness in
  `tests/oracle.rs` asserts the class and reason, not merely that an error occurred.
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
