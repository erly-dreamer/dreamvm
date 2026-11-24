# `erly-crashdump`

**Layer:** 2 (offline `erl_crash.dump` reader, encoder, and CBOR schema)

## Purpose and ownership

`erly-crashdump` provides a bounded-memory, zero-copy `&[u8]` parser (`reader`) for OTP `erl_crash.dump` files (caller-supplied slice or mmap), an OTP text crashdump emitter (`encode`), and pure structured crashdump/reproducer CBOR schemas (`cbor`, enabled by `encode`).

## Boundaries

- **In scope:** Lazy section indexing, process/port/ETS/atom/allocator/stack decoding, OTP text emission without pulling `memmap2` when `default-features = false, features = ["encode"]`, and structured postmortem schemas.
- **Out of scope:** Live VM signal trapping and runtime state collection (`dreamvm-host-runtime`).

## Testing

Real OTP crashdump fixtures, encoder-to-reader round-trips, and truncated/malformed input resilience tests.
