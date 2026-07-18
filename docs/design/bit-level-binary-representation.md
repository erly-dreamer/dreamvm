# Bitstrings and sub-binaries

DREAM represents Erlang bitstrings at bit precision. Binary matching,
construction, comparison, hashing, display, and ETF conversion all preserve
the same significant bits as OTP, including values whose size is not divisible
by eight.

This page records the current representation and its invariants. The public
crate surface is summarized in [the `dreamvm-term` scope
document](../crates/dreamvm-term.md).

## Representation

Three types divide the work:

- `Boxed::Binary(Arc<[u8]>)` stores values whose bit length is divisible by
  eight.
- `BitBinary` stores a bit offset and bit length over shared `Arc<[u8]>`
  backing for values with a partial final byte.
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
- If the view is also byte-aligned, DREAM reuses the whole backing allocation
  or copies the selected byte slice.
- If an eight-bit-multiple view starts at a non-byte-aligned offset, DREAM
  repacks its significant bits into an offset-zero binary.
- Otherwise the result is `BitBinary`, retaining the shared backing and exact
  bit window.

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

The primary differential fixtures are `bin_match_bits`,
`bin_construct_bits`, `bitstring_predicates`, and `bitstring_badarg`. They
cover sub-byte extraction and construction, re-matching, type predicates,
sizes, and invalid binary-only operations against the pinned OTP runtime.

## OTP correspondence

OTP's implementation is in `erts/emulator/beam/erl_bits.h` and
`erts/emulator/beam/erl_bits.c`:

- `ErlHeapBits` stores small bitstrings with a size in bits.
- `BinRef` owns refcounted backing storage.
- `ErlSubBits` describes a `start` and `end` bit window and also carries match
  contexts through its mutable form.

DREAM does not copy OTP's heap layout. `Arc<[u8]>` provides the shared backing,
`BitBinary` provides the value view, and `BinaryMatchContext` provides the
mutable cursor. These types preserve the observable model without importing C
pointer tagging into the Rust term representation.

Binary values are not identity objects, so this representation belongs in
`dreamvm-term`; ADR 0004's canonical identity boundary for atoms, pids,
references, ports, and node names is not involved.

## Remaining offset-sharing work

`Boxed::Binary` has shared bytes but no offset and length fields. A
byte-aligned sub-binary therefore copies its selected slice unless it spans the
entire backing allocation. The binary value is correct, but the representation
is observably incompatible with OTP: it misses zero-copy sub-binary behavior
and `binary:referenced_byte_size/1` cannot report a larger retained backing
allocation.

The B-2 backlog item owns that performance work. It needs a benchmark and
differential coverage for matching, `binary:part`, `split_binary`, ETF, NIFs,
ETS keys, sends, and `binary:referenced_byte_size/1`. It must not change the
value-level rule that every bitstring with a whole-byte length is a binary.
