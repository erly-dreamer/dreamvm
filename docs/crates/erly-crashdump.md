# `erly-crashdump`

**Layer:** 2 (offline `erl_crash.dump` reader, encoder, and CBOR schema)

## Purpose and ownership

`erly-crashdump` provides a bounded-memory, zero-copy `memmap2` parser (`reader`) for multi-gigabyte OTP `erl_crash.dump` files, an OTP text crashdump emitter (`encode`), and pure structured crashdump/reproducer data models.

## Boundaries

- **In scope:** Lazy section indexing, process/port/ETS/atom/allocator/stack decoding, OTP text emission without pulling `memmap2` when `default-features = false, features = ["encode"]`, and structured postmortem schemas.
- **Out of scope:** Live VM signal trapping and runtime state collection (`dreamvm-host-runtime`).

## Testing

Real OTP crashdump fixtures, encoder-to-reader round-trips, and truncated/malformed input resilience tests.
