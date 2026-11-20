# dreamvm-bif-lists

Layer: 6 (see `crates/xtask/src/check_layers.rs`)

## Purpose

`dreamvm-bif-lists` registers native `lists:*` BIF implementations on
`dreamvm-core-bif` via `CoreBifRegistration`. Its `src/core_bifs.rs` entries
cover `lists:seq/2`, `lists:seq/3`, and `lists:subtract/2` (`--`), while fast
inline list operations (`member/2`, `reverse/2`, `keyfind/3`, `keymember/3`,
`keysearch/3`) execute directly in `dreamvm-core-bif` and `dreamvm-core-exec`,
and higher-order functions run from loaded OTP `lists.beam`.

The crate is sans-I/O and `#![forbid(unsafe_code)]` (workspace lints).
Application code calls Erlang's `lists` module rather than importing this crate
directly; VM composition roots link its registrations via
`dreamvm_bif_lists::core_bif_link_anchor()`.

## Semantics

Behavior matches the OTP 29 release pinned in `mise.toml` (`erl_bif_lists.c` and
`lib/stdlib/src/lists.erl`):

- `lists:seq/2` delegates to `seq(First, Last, 1)` and raises `badarg` when
  either endpoint is not an integer or when `First - Last > 1`.
- `lists:seq/3` validates integer endpoints and step, rejects a zero step when
  `First =/= Last` (and rejects `seq(N, N, 0)` per OTP `lists:seq/3` rules
  except when the range is empty with a non-zero step sign), and constructs the
  proper list directly on the caller's `HeapMut` (`SPACE_YOUNG` with
  `OverflowScratch` fallback when young capacity is exceeded). Large or bignum
  endpoints raise `badarg` or `system_limit` according to OTP's range rules.
- `lists:subtract/2` validates both proper-list spines before building the
  result, then removes the first exact (`term_eq_exact`, `=:=`) occurrence of
  each right-hand element from the left-hand list while preserving original
  element order. Improper lists on either side raise `badarg`.

`lists:reverse/1` and `lists:suffix/2` remain ordinary BEAM wrappers in
`lists.beam` so tracing and stacktraces observe OTP's wrapper frames.

## Dependencies

- `dreamvm-core-word` (layer 4): `RawWord` tags and immediate integer helpers.
- `dreamvm-core-heap` (layer 5): `HeapMut`, `TurnRead`, cons allocation, and
  `term_eq_exact`.
- `dreamvm-core-bif` (layer 5): `CoreBifEnv`, `BifVal`, `BifRet`, `BifErr`, and
  `CoreBifRegistration`.
- `inventory`: static BIF slice registration.

## Verification

- Crate unit tests verify `CoreBifRegistration` inventory presence and link
  anchoring.
- Dual-engine OTP 29 differential tests in `dreamvm-core-jit`
  (`wave4_peripheral_bifs_otp29`) and CLI conformance suites verify `lists:seq`
  and `lists:subtract` across interpreter and Cranelift JIT execution against
  pinned C BEAM.
- `tests/oracles/lists_oracle.toml` retains pinned OTP reference vectors.

Run focused checks with:

```bash
mise exec -- cargo nextest run -p dreamvm-bif-lists
```
