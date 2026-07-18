# Offset-sharing byte-aligned sub-binaries

Status: proposed performance work. The shared byte backing is implemented;
offset-sharing for ordinary binaries is not.

## Current representation

`Boxed::Binary` stores `Arc<[u8]>`. Cloning or sending a binary can retain the
bytes without copying, and starting a binary match shares the same allocation
with `BinaryMatchContext`.

`BitBinary` already represents a bit offset and bit length over shared backing,
but it is reserved for values whose length is not divisible by eight. A BEAM
binary is defined by its value length, not its backing offset, so using
`BitBinary` for a whole-byte-length slice would give `is_binary/1` the wrong
answer.

`Term::bitstring` therefore handles whole-byte-length values as follows:

- a view spanning the complete allocation reuses the `Arc`;
- an aligned view into part of the allocation copies its byte slice; and
- an unaligned view is repacked into a new offset-zero binary.

The byte value is correct, but `binary:referenced_byte_size/1` makes the backing
representation observable. The remaining work is therefore BEAM-compatibility
work as well as avoiding the copy in the second case.

## Proposed representation

Give `Boxed::Binary` a byte window over its shared allocation:

```rust
struct Binary {
    data: Arc<[u8]>,
    byte_offset: usize,
    byte_len: usize,
}
```

The exact private shape may differ, but the value must remain an ordinary
binary throughout `ReprView`, comparison, hashing, ETF, BIFs, NIF codecs, ETS,
messages, and binary matching. Callers that only need bytes should continue to
receive a slice rather than learning about backing offsets.

Creating `binary:part/2,3`, `split_binary/2`, or a byte-aligned match tail can
then clone the `Arc` and adjust the window. A partial-byte result still uses
`BitBinary`.

## Observable behavior

The change is mostly unobservable because binaries are immutable, with one
important exception: `binary:referenced_byte_size/1` must return the size of
the retained backing allocation for a view, matching OTP. A small slice may
therefore keep a large allocation alive. That retention is part of OTP's
refcounted sub-binary behavior, not something DREAM should silently hide.

The implementation must preserve:

- value-level `is_binary/1`, `bit_size/1`, and `byte_size/1` results;
- byte-for-byte comparison, ordering, hashing, and ETF output;
- binary-only BIF argument behavior;
- `binary:referenced_byte_size/1` backing-size reporting;
- destination-aware term copying and cross-thread safety; and
- partial-byte `BitBinary` behavior.

## Measurement

Do not land the representation only because it resembles OTP. Measure workloads
where the copy is visible:

- repeated parsing of a large binary into byte-aligned fields;
- `binary:part` and `split_binary` over a large source;
- fan-out of extracted slices to several processes; and
- a retention case where a small slice keeps a large parent allocation alive.

Report instructions, allocation volume, and peak retained memory. Compare the
same calls with the pinned OTP runtime and run the binary differential fixtures
for matching, part/split, ETF, NIF conversion, ETS keys, sends, and
`binary:referenced_byte_size/1`.
