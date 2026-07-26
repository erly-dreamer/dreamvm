# Offset-sharing byte-aligned sub-binaries

Status: shared-window substrate, Rustler checked sub-binaries,
`binary:part/2,3`, `split_binary/2`, and partial-byte ownership implemented;
performance measurement remains.

## Current representation

`Boxed::Binary` stores a private offset and length over `Arc<[u8]>`. Cloning,
sending, and starting a binary match retain the exact byte window and shared
owner without teaching value consumers about backing offsets.

`BitBinary` represents a bit offset and bit length over shared backing plus an
earlier retained root when unaligned repacking separates value bytes from
ownership. It is reserved for values whose length is not divisible by eight.
A BEAM binary is defined by its value length, not its backing offset, so using
`BitBinary` for a whole-byte-length slice would give `is_binary/1` the wrong
answer.

`Term::bitstring` and `Term::binary_subrange` handle whole-byte-length values
as follows:

- a fresh value spanning the complete allocation may reuse the `Arc`;
- an aligned view through 64 bytes copies into independent small storage;
- a larger aligned view clones the `Arc` and records its byte window; and
- an unaligned view is repacked into offset-zero value bytes, releases its
  source through 64 bytes, and otherwise retains the original root alongside
  those canonical bytes.

The 64-byte threshold comes from OTP's `ERL_ONHEAP_BINARY_LIMIT` and
`erts_build_sub_bitstring`. It prevents a tiny view from retaining a large
parent while preserving cheap large parsing. `binary:referenced_byte_size/1`
makes the choice observable.

## Representation boundary

The private shape is equivalent to:

```rust
struct Binary {
    data: Arc<[u8]>,
    byte_offset: usize,
    byte_len: usize,
    retained_unaligned_root: Option<Arc<[u8]>>,
}
```

The value remains an ordinary
binary throughout `ReprView`, comparison, hashing, ETF, BIFs, NIF codecs, ETS,
messages, and binary matching. Callers that only need bytes should continue to
receive a slice rather than learning about backing offsets.

Rustler's checked `Binary::make_subbinary`, byte-aligned match tails,
`binary:part/2,3`, and `split_binary/2` use the window. Partial-byte extraction
uses the same 512-bit threshold and retains the original root above it.

## Observable behavior

The change is mostly unobservable because binaries are immutable, with one
important exception: `binary:referenced_byte_size/1` returns the size of the
retained backing allocation for a large view, matching OTP. A 65-byte slice may
therefore keep a large allocation alive; a 64-byte slice does not. BEAM callers
can use `binary:copy/1` to release the parent deliberately.

An unaligned whole-byte value must repack its value bytes for DREAM's borrowed
slice API. Above the threshold it therefore temporarily carries both those
canonical bytes and the original retained root. This is a narrow correctness
cost, not a reason to introduce a general binary-storage framework; revisit a
bit-offset-native byte view only if measurement makes this rare path material.

The implementation must preserve:

- value-level `is_binary/1`, `bit_size/1`, and `byte_size/1` results;
- byte-for-byte comparison, ordering, hashing, and ETF output;
- binary-only BIF argument behavior;
- `binary:referenced_byte_size/1` backing-size reporting;
- destination-aware term copying and cross-thread safety; and
- partial-byte `BitBinary` behavior.

## Measurement

Measure the landed call sites on workloads where the copy is visible:

- repeated parsing of a large binary into byte-aligned fields;
- `binary:part` and `split_binary` over a large source, attributing the two
  call paths separately;
- fan-out of extracted slices to several processes; and
- a retention case where a small slice keeps a large parent allocation alive.

Report instructions, allocation volume, and peak retained memory. Compare the
same calls with the pinned OTP runtime and run the binary differential fixtures
for matching, part/split, ETF, NIF conversion, ETS keys, sends, and
`binary:referenced_byte_size/1`.
