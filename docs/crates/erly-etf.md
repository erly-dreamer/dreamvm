# `erly-etf`

**Layer:** 1 (binary wire and term text formats)

## Purpose and ownership

`erly-etf` owns the sans-I/O Erlang External Term Format (`131` tag family) encoder, decoder, and streaming visitor, plus optional features for `erlang:decode_packet/3` 15-grammar framing (`packet`), `file:consult` Erlang term parsing (`consult`), C `ei` term text formatting and parsing (`ei`), and `io_lib:format` rendering (`io-lib`).

## Boundaries

- **In scope:** Complete OTP 29 ETF tag decoding and canonical encoding, IEEE-754 total term ordering, bounded untrusted byte decoding without panics, packet header framing, and `io_lib`/`ei` text rendering.
- **Out of scope:** Direct `RegionOwner` heap materialization (`dreamvm-core-heap` and `dreamvm-etf`), socket I/O (`erly-dist`), and `.beam` container parsing (`erly-beam`).

## Testing

Property round-trips, malformed-input fuzzing, and differential oracle suites against pinned OTP `term_to_binary`, `binary_to_term`, `erlang:decode_packet/3`, `io_lib:format/2`, and `libei`.
