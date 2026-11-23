# dreamvm-bif-jiffy

Layer: 6 (see `crates/xtask/src/check_layers.rs`)

## Purpose

`dreamvm-bif-jiffy` provides a pure-Rust implementation of `jiffy:encode/{1,2}`
and `jiffy:decode/{1,2}` on `dreamvm-core-bif` (`src/core_bifs.rs`), matching
jiffy 2.0.1's EJSON term mapping, option grammar, and structured error shapes
without loading jiffy's C NIF.

The crate is sans-I/O and `#![forbid(unsafe_code)]` (workspace lints). VM
composition roots link its four `CoreBifRegistration` entries via
`dreamvm_bif_jiffy::core_bif_link_anchor()`.

## EJSON mapping

| EJSON term | JSON value |
| --- | --- |
| `true`, `false`, `null` (or `nil` with `use_nil`) | corresponding JSON literal |
| integer or bignum | decimal JSON number |
| float | shortest round-trip JSON number (`-0.0` formatted as `0.0`) |
| UTF-8 binary | JSON string |
| other atom | JSON string containing the atom name |
| proper list | JSON array |
| map | JSON object (`return_maps` on decode) |
| `{[{Key, Value}, ...]}` | order-preserving EJSON object (default decode shape) |
| `{json, IoData}` | pre-encoded JSON fragment emitted verbatim |

`encode/2` supports `uescape`, `pretty`, `force_utf8`, `use_nil`,
`escape_forward_slashes`, `{bytes_per_red, N}`, and `{bytes_per_iter, N}`.
`decode/2` supports `return_maps`, `use_nil`, `{null_term, Atom}`,
`return_trailer`, `dedupe_keys`, `copy_strings`, `{bytes_per_red, N}`, and
`{bytes_per_iter, N}`.

## Errors

Exception classes and reason shapes follow jiffy 2.0.1:

| Failure | Reason |
| --- | --- |
| non-UTF-8 binary without `force_utf8` | `{invalid_string, Binary}` |
| malformed EJSON object member | `{invalid_object_member, Item}` or `{invalid_object_member_arity, Item}` |
| unsupported EJSON object key | `{invalid_object_member_key, Key}` |
| unsupported EJSON term | `{invalid_ejson, Term}` |
| non-iodata decode input or non-list decode options | `function_clause` |
| unrecognized or malformed option | `badarg` |
| floating-point range overflow | `{range, SourceBinary}` (after full syntax validation) |
| incomplete JSON | `{Position, truncated_json}` |
| trailing bytes without `return_trailer` | `{Position, invalid_trailing_data}` |
| syntax fault | `{Position, invalid_literal \| invalid_string \| invalid_number \| invalid_json}` |

`Position` is jiffy's 1-based byte offset.

## Implementation

- `src/parser.rs` ports jiffy 2.0.1's `decoder.c` state machine using an
  explicit heap-allocated nesting stack (no native recursion limit), arbitrary
  precision integer promotion via `num-bigint`, `dedupe_keys` tracking, and
  deferred `{range, Raw}` reporting.
- `src/core_bifs.rs` reads and constructs EJSON terms on the caller's
  `RegionOwner` heap through `dreamvm-core-bif` (`CoreBifRegistration`),
  borrowing `RefcBin`, `SubBin`, and `<= 64 B` `HeapBin` inputs without
  intermediate `.to_vec()` copies, using `dreamvm_core_word::format_float`
  for Ryu float formatting, and building `<= 32`-pair `return_maps` objects on
  fixed stack buffers.

## Dependencies

- `dreamvm-core-word` (layer 4), `dreamvm-core-heap` (layer 5), and
  `dreamvm-core-bif` (layer 5): term words, Ryu float formatting, heap builders,
  and `CoreBifRegistration`.
- `num-bigint` and `inventory`.

## Verification

- Unit tests in `src/parser.rs` cover grammar edge cases, surrogate pairs,
  bignum promotion, `return_trailer`, `dedupe_keys`, and 1-based fault offsets.
- Dual-engine OTP 29 differential tests in `dreamvm-core-jit`
  (`wave4_peripheral_bifs_otp29`) and CLI JSON differentials verify encode and
  decode parity.
- `tests/oracles/jiffy_oracle.toml` holds pinned jiffy 2.0.1 vectors
  regenerable via `cargo xtask gen-jiffy-oracle`.

Run focused validation per the [working loop](../process/loop.md):

```bash
mise exec -- cargo nextest run -p dreamvm-bif-jiffy
```
