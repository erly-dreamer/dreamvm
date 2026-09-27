# Bitstrings and sub-binaries

DREAM represents Erlang bitstrings at bit precision. Binary matching,
construction, comparison, hashing, display, and ETF conversion all preserve
the same significant bits as OTP, including values whose size is not divisible
by eight.

This page records the current representation and its invariants. The public
crate surface is summarized in [the `dreamvm-term` scope
document](../../crates/dreamvm-term.md).

## Representation

Three types divide the work:

- `Boxed::Binary(BinaryData)` stores values whose bit length is divisible by
  eight as a private byte window over `Arc<[u8]>`, plus the original retained
  root only when a large unaligned view had to be repacked.
- `BitBinary` stores a bit offset and bit length over `Arc<[u8]>` value
  backing for values with a partial final byte, plus an earlier retained root
  only when a large view came through an unaligned repack.
- `BinaryMatchContext` stores shared backing, the current bit position, and
  the end position while bytecode executes a binary match.

`BinaryBuilder` owns a growable byte buffer while `bs_create_bin` appends
integer, float, UTF, binary, and bitstring segments. Finishing the builder
passes the bytes and exact bit length to `Term::bitstring`.

Bits are numbered from the most significant bit of each byte. `BitBinary`
uses `u64` offsets and lengths, while matching and construction enforce the
runtime's size bounds before converting to platform indices.

## Canonical representation

`Term::bitstring(data, bit_offset, bit_len)` is the canonical constructor.
The value's length, not its backing offset, decides whether it is a binary:

- If `bit_len` is divisible by eight, the result is `Boxed::Binary`.
- If the view is also byte-aligned, DREAM reuses the whole backing allocation,
  copies a selected value through 64 bytes, or retains a larger shared window.
- If an eight-bit-multiple view starts at a non-byte-aligned offset, DREAM
  repacks its significant bits into offset-zero value bytes. Through 64 bytes
  that releases the source; above 64 bytes the private representation also
  retains the original root for OTP-compatible ownership accounting.
- Otherwise the result is `BitBinary`. An extracted result through 512 bits
  is repacked into independent, right-sized, offset-zero storage; a larger
  result retains its exact window and original refcounted root.

This distinction is observable. In Erlang, any bitstring whose length is a
multiple of eight is a binary, even when it was extracted from the middle of a
byte. Keeping that value as `BitBinary` would make `is_binary/1` depend on an
invisible storage detail.

Canonicalization also keeps equality, ordering, and hashing independent of
the path used to build a value. `Term::bigint` follows the same pattern by
demoting an in-range bignum to an immediate integer.

## Matching and construction

`BinaryMatchContext` is DREAM's counterpart to OTP's match-context form of
`ErlSubBits`. It advances a bit cursor over shared backing and can be created
from either a binary or a `BitBinary` view. Extracting a field or the remaining
tail calls `Term::bitstring`, so the result receives the canonical value
representation.

Match attempts use commit-on-success semantics. A failing clause does not
leave the source cursor advanced. The representation does not change that
rule; it only determines how a successful extracted value is stored.

A constant binary-pattern size can exceed the runtime's bit-position domain.
OTP retains a compact operand past the host word as a valueless overflow and
makes its tail test fail. Fixed combined integer and binary fields also name
their actual bit count as `size * unit`; individually bounded operands can
still produce an unrepresentable product. DREAM accepts both positive
impossibilities, lowers them to an operand-free failure marker, restores any
progress made earlier in the combined match, and skips its suffix commands.
`ensure_at_least` keeps its separate fixed-prefix-plus-unit-residue meaning.
Negative sizes and oversized live counts, units, registers, or literal values
remain typed load errors.

`BinaryBuilder` writes fields MSB-first across byte boundaries. Its final
buffer may become an ordinary binary or a `BitBinary`; there is no special
"unaligned" failure for a valid bitstring result.

## Observable contracts

- `is_binary/1` is true when the bit length is divisible by eight.
- `is_bitstring/1` is true for both binaries and partial-byte bitstrings.
- `bit_size/1` returns the exact significant-bit count.
- `byte_size/1` rounds the bit count up to the number of storage bytes.
- `size/1` uses the whole-byte count, rounding down for a partial final byte.
- Binary and bitstring comparison reads significant bits MSB-first, then
  compares bit lengths, matching OTP term order.
- Hashing uses significant bits rather than raw backing bytes or offsets.
- ETF uses `BINARY_EXT` for binaries and `BIT_BINARY_EXT` for partial-byte
  values.
- Formatting writes full bytes followed by `Value:Bits` for a partial final
  byte.
- `binary:referenced_byte_size/1` accepts every bitstring despite OTP's public
  `binary()` type spec. Small partial values report `bit_size div 8`; larger
  values report their retained root allocation.

The primary differential fixtures are `bin_match_bits`,
`bin_construct_bits`, `bitstring_predicates`, `bitstring_badarg`, and
`bs_match_huge_tail`. They cover sub-byte extraction and construction,
re-matching, type predicates, sizes, invalid binary-only operations, and
positive match sizes through and beyond the host word against the pinned OTP
runtime.

## OTP correspondence

OTP's implementation is in `erts/emulator/beam/erl_bits.h` and
`erts/emulator/beam/erl_bits.c`:

- `ErlHeapBits` stores small bitstrings with a size in bits.
- `BinRef` owns refcounted backing storage.
- `ErlSubBits` describes a `start` and `end` bit window and also carries match
  contexts through its mutable form.

DREAM does not copy OTP's heap layout. A private whole-byte window over
`Arc<[u8]>` provides binary values, `BitBinary` provides partial-byte views,
and `BinaryMatchContext` provides the mutable cursor. These types preserve the
observable model without importing C pointer tagging into the Rust term
representation.

Binary values are not identity objects, so this representation belongs in
`dreamvm-term`; ADR 0004's canonical identity boundary for atoms, pids,
references, ports, and node names is not involved.

## Shared whole-byte windows

`Boxed::Binary` carries canonical value backing, a private byte offset and
length, and, only for a large unaligned repack, an additional owner for the
original root. `BitBinary` carries the analogous retained owner when a large
partial-byte view is extracted from that repacked value. `ReprView`,
comparison, hashing, ETF, and codecs continue to see only significant value
bits. Match contexts preserve the hidden window and retained owner, so any
later large extraction keeps the same root. Cloning, destination copying, and
detaching clone the immutable window and applicable `Arc` ownership.

`Term::binary_subrange` follows OTP's `erts_build_sub_bitstring`: a selected
value through 64 bytes becomes independent small storage, while a larger value
retains the root refcounted allocation. `binary:referenced_byte_size/1` reports
that allocation, making the retention rule observable. Nested subranges stay
relative to the current value and keep the original root above the threshold.

`Term::bitstring_subrange` applies the same rule at bit precision: through 512
bits it releases the parent, and above 512 bits it retains the original root
across nested extraction, unaligned whole-byte repacking, re-matching, clone,
detach, and destination copy.

Under `term-heap-kernel-migration`, the live resident binary-match range path
applies that rule without reconstructing an owning `Term`. Its move-only
prepared source retains either inline bytes or one immutable binary lease.
Above 512 bits, aligned whole-byte and partial-bit results clone the checked
lease window. An unaligned whole-byte result stores canonical offset-zero
bytes in a fallibly allocated `ThinArc` whose header retains the source's
original root and retained-byte charge. Prepared roots enter the same form,
and a later unaligned repack copies the original root header rather than
retaining an intermediate canonical buffer. Binary windows therefore remain
byte-aligned, while collection relocation and final drop follow the existing
lease record. The selected `erlang:binary_part/{2,3}` and
`binary:part/{2,3}` providers consume this lower range through a call-branded
opaque recipe and the ordinary destination build. They receive neither the
source owner nor raw range coordinates.

The default `binary:part` providers use the checked byte subrange API.
`erlang:split_binary/2` uses the checked bit subrange API so its two results
apply the threshold independently, and `binary:referenced_byte_size/1` exposes
the result for both binary and partial-byte values. Pinned-OTP differentials
cover the 511/512/513-bit boundary, nested unaligned retention, split errors,
predicate behavior, and unchanged rejection by other binary-only operations.
Remaining work here is measuring both avoided copies and the cost of a
long-lived view retaining a large parent. The value-level rule remains: every
bitstring with a whole-byte length is a binary.
