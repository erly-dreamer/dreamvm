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
| `integer`                       | number (integer)                  |
| `float`                         | number (float, via serde_json)    |
| `atom 'true'`                   | `true`                            |
| `atom 'false'`                  | `false`                           |
| `atom 'null'`                   | `null`                            |
| other `atom`                    | JSON string (atom name as UTF-8)  |
| `binary` (UTF-8)                | JSON string                       |
| proper list `[T1, T2, ...]`     | JSON array                        |
| `[]` (nil)                      | JSON array `[]`                   |

### Deferred from v0.3 scope

- **`jiffy:encode/2` and `jiffy:decode/2` (option-bearing variants).** jiffy's option
  matrix is large: `encode/2` accepts `[pretty, force_utf8, use_nil, ...]`; `decode/2`
  accepts `[return_maps, dedupe_keys, ...]`. The v0.3 acceptance demonstration does not
  require any of these options. Engineering reason: adding option parsing before the option
  matrix is fully specced invites half-baked option handling that needs a rewrite when the
  full set lands. Options land in a follow-up sub-chunk once the v0.3 NIF-compat layer is
  more settled.

- **Map encoding/decoding (`Repr::Map`).** `dreamvm-term::Repr::Map` has a usable
  `Vec<(Term, Term)>` placeholder shape. However, the worktree-parallel A2 chunk may
  reshape it. To minimise rebase conflict risk, map support is deferred to a follow-up
  sub-chunk to land after A2 merges. Engineering reason: any map encoding here that touches
  the internal `Repr::Map` layout will conflict if A2 changes that layout; a post-A2
  follow-up is the zero-conflict path.

- **Proplist `[{K, V}, ...]` -> JSON object encoding.** Proplist detection requires
  inspecting each list element as a 2-tuple; it adds complexity and the v0.3 headline
  does not require it. Deferred to a follow-up alongside map support.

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

- **Unit tests** (in `src/lib.rs`): cover each mapping rule (integer, float, true/false/null,
  atom-as-string, binary-as-string, list, nil) for both encode and decode. Round-trip tests
  for symmetric cases. Error path tests for invalid JSON and un-encodable types.
- **Differential oracle** (`tests/oracles/jiffy_oracle.toml`): hand-curated values
  verified against `serde_json` round-trips. jiffy is not OTP-bundled; generating the
  oracle against a real jiffy install would require building jiffy as part of the OTP
  toolchain, which is out of scope for v0.3. The xtask gen-oracle pattern is documented
  as deferred for this reason. Simple cases (integers, booleans, strings, arrays) are
  curated by hand and verified in `tests/oracle.rs`.

## Runtime stance

Sans-io. Pure function calls; no I/O, no async, no `tokio`. Per ADR 0002.

## Dependencies

- `dreamvm-term` (workspace dep). `Term`, `Repr`.
- `dreamvm-error` (workspace dep). `Exception`.
- `dreamvm-bif-macro` (workspace dep). `#[bif]` attribute.
- `dreamvm-bif-traits` (workspace dep). `SchedulingPolicy`, `BifProcess`.
- `serde_json` (version-pinned in crate `Cargo.toml`). JSON encode/decode backend.

Does not depend on `dreamvm-interp`; the dependency flows the other way. Layer 6;
same-layer DAGs are allowed (per ADR 0001).

## Definition of done (v0.3 B5)

- `jiffy:encode/1` and `jiffy:decode/1` implemented via `#[bif]`.
- All term-JSON mapping rules exercised by unit tests (13+ test cases).
- Differential oracle for hand-curated simple values committed under
  `crates/dreamvm-bif-jiffy/tests/oracles/jiffy_oracle.toml`; `tests/oracle.rs`
  asserts DREAM's BIF output matches every entry.
- All five preflight gates green: `cargo fmt --check --all`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `cargo build --workspace`, `cargo test --workspace`,
  `cargo xtask check-layers`.
- Scope doc at `Status: ready`.

## Open questions

(none at v0.3 ship)
