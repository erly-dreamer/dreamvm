# Term heap word representation proof

Status: safe feature-gated proof, no production representation change

## Outcome

The selected hybrid address direction has one viable exact 64-bit word
partition. The packet preserves direct process addresses without reserving bit
48, gives external owners practical slot and offset ranges, fits a flat object
header through DREAM and OTP's 64-bit process-heap ceiling, and keeps
forwarding and other heap-control states outside ordinary execution values.

This result clears the bit-budget and safe address-round-trip part of V0. It
does not authorize a production constructor change. Slot reuse depends on the
separate root and edge authority proof establishing that no old execution word
survives owner retirement. Native frames, re-entry, public borrows, and every
runtime root must join that proof before integration.

The proof lives in the `dreamvm-term` integration test and compiles only with
`term-heap-word-proof`. It defines private shadow types and does not alter
`Term`, its constructors, its public API, GC, mailboxes, the interpreter, or
native execution.

## Execution word

Every execution value is an eight-byte, eight-aligned word. The low three bits
select one primary class.

| Bits `[2:0]` | Class | Payload |
| --- | --- | --- |
| `000` | Direct process boxed object | Complete eight-aligned process address |
| `001` | Direct process cons | Complete eight-aligned process address |
| `010` | Small integer | Signed i61 in bits `[63:3]` |
| `011` | Atom | Canonical 24-bit atom-registry index; upper payload bits must be zero |
| `100` | External boxed object | Owner slot plus word offset |
| `101` | External cons | Owner slot plus word offset |
| `110` | Special | Exact `nil` or interpreter-private `non_value` code |
| `111` | Heap control | Never a valid execution value |

The direct forms consume only the low alignment bits. Every other address bit,
including bit 48 and higher bits, remains pointer payload. Zero is invalid.
Encoding exposes allocation provenance, and the test recovers the pointer with
Rust's exposed-provenance API while the allocation remains alive. It compares
addresses and never dereferences the recovered pointer.

That safe round trip does not authenticate arbitrary numeric input. A forged
nonzero aligned word is structurally representable. Production dereference
still requires the held `RunLease` and `RegionSet` to establish that the
address names a live object boundary in the process heap. The representation
packet intentionally does not fabricate that authority.

The immediate forms retain the current i61 and 24-bit atom contracts. All
unknown special codes are malformed. `non_value` can be decoded by the
interpreter boundary but the public-value decoder rejects it.

## External owner word

External words use this fixed partition:

```text
63                         31 30                         3 2       0
+----------------------------+----------------------------+---------+
| 33-bit owner word offset   | 28-bit nonzero owner slot | primary |
+----------------------------+----------------------------+---------+
```

The exact ranges are:

- owner slots `1..=268435455`;
- word offsets `0..=8589934591`; and
- owner capacity `8589934592` words, or 64 GiB at eight bytes per word.

Slot zero is permanently invalid, so zero-filled or malformed external words
fail before table access. Boxed and cons references retain distinct primary
tags, so list and object classification does not consume owner payload bits.

The range judgment uses repository and OTP facts rather than the tiny shadow
workload:

- `erly-beam-format` parses IFF chunk lengths as big-endian `u32` values and
  refuses an encoded chunk above the 4 GiB wire ceiling;
- OTP `erl_term.h:322-323` caps a tuple at `(1 << 24) - 1` elements, so its
  header and complete element array occupy 128 MiB of eight-byte words;
- the selected fragment design is segmented, so one external graph can span
  several owner slots rather than requiring one monolithic allocation; and
- the current fragment tournament's `ProcessAttachmentMetadata` is 16 bytes
  on the supported 64-bit target. Filling the slot space would therefore
  require almost 4 GiB of attachment records before allocator or table
  overhead.

The 64 GiB value is a per-owner or per-segment limit, not a limit on all
external data reachable by a process. If a later flat object family requires
one contiguous external object beyond this bound, the partition must be
reopened before that family migrates. It must not silently truncate or add an
unclassified indirect form.

### Epoch and reuse authority

The word does not contain an owner generation. A table generation cannot be
compared to a value that is absent from the word, so the contract instead uses
epoch-scoped access and quiescent slot reuse:

1. Every external resolution first compares a nonzero `u64` access-ticket
   epoch with the attachment-table epoch.
2. Owner retirement and replacement require proof that the slot has no live
   root or interior edge.
3. Replacement advances the epoch with checked arithmetic, invalidating every
   older access ticket before the slot can resolve again.
4. Epoch `u64::MAX` is terminal. Replacement fails without changing the owner
   or wrapping to zero.

The packet models those laws with explicit results from a future stopped-
process root and interior scan, then tests stale tickets, live-slot rejection,
reuse after quiescence, and terminal epoch exhaustion. Its modeled edge count
is proof-harness accounting. It is not a proposed per-word counter, refcount,
or owner-table operation on construction or projection. The epoch has
`u64::MAX` usable nonzero states. This is an exact finite budget, not an
unlimited-reuse claim.

The model does not prove the production quiescence premise. The centralized
root inventory, fragment manifests, suspended native state, call fragments,
and borrow and re-entry types must make an unrecorded stale word impossible.
If that authority proof fails, the 28-bit slot plus 33-bit offset selection is
invalid and V0 must reopen the word partition for an in-word owner ticket.

## Heap-control word

Primary tag `111` belongs only to heap storage controlled by the allocator or
collector. Bits `[5:3]` select a secondary class.

| Bits `[5:3]` | Class | Payload |
| --- | --- | --- |
| `000` | Object header | Eight-bit object kind and 50-bit payload-word count |
| `001` | Forwarding | Checked to-space word offset |
| `010` | Uninitialized | Payload must be zero |
| `011` | Free | Payload must be zero |
| `100..111` | Reserved | Always malformed |

An object header uses bits `[13:6]` for the kind and bits `[63:14]` for the
payload-word count. The selected kinds cover every current `Boxed` family plus
the transitional `LegacyOwned` descriptor. Unknown kind zero and codes above
the selected set are malformed.

The 50-bit count admits `(1 << 50) - 1` payload words. Including the header,
one object can occupy exactly `1 << 50` words or `1 << 53` bytes. This equals
the current 64-bit heap ceiling in `dreamvm-gc/src/heap.rs`, sourced from OTP
`erts/emulator/beam/erl_gc.c:278-279`:

```text
((Uint64)1 << 53) / sizeof(Eterm)
```

Forwarding stores a to-space word offset in bits `[63:6]`, but the decoder
accepts only `0..(1 << 50) - 1`, matching the same heap ceiling. Bounds and
byte-offset arithmetic are checked against the actual to-space before use.
Header, forwarding, uninitialized, and free words are all rejected by the
execution-word decoder. The separate Rust shadow types expose no conversion
from heap control to execution value.

## Narrower-pointer fallback

The candidate remains the same aligned `u64` on a 32-bit host. Direct addresses
must have zero upper 32 bits. External references and headers keep identical
bits, while the safe backend rejects an owner resolution or allocation whose
byte end exceeds the narrower address space. The value therefore occupies two
native 32-bit machine words without claiming 64-bit hot-path parity.

Attachment validates the complete aligned owner extent with checked byte
arithmetic before publishing a table entry. A later resolution still checks
its requested subrange. Property and boundary tests exercise the simulated
32-bit address ceiling, direct-address encoding, complete owner admission,
external resolution, near-`u64` overflow, and oversized-header rejection. This
checkout has only `x86_64-unknown-linux-gnu` installed, so an actual 32-bit
standard library compile was not available for this packet. The feature has an
explicit compile boundary accepting only Rust's 32-bit and 64-bit pointer
targets.

Extent arithmetic widens the exclusive end to `u128`. The final aligned
64-bit word at address `u64::MAX - 7` is therefore admitted and resolved, with
its exclusive end exactly `1 << 64`; extending that owner by one more word is
rejected as outside the 64-bit address space.

## Mechanical evidence

Run the complete packet with:

```console
cargo test -p dreamvm-term --features term-heap-word-proof \
  --test term_heap_word_proof
```

The tests cover:

- compile-time size and alignment assertions;
- every primary tag and disjoint tag assignment;
- small, atom, external, header, and forwarding property round trips;
- direct pointer provenance and address round trips without dereference;
- addresses using bit 48, higher address bits, and the highest aligned `u64`;
- null, alignment, atom-ceiling, special-code, owner-slot, offset, object-kind,
  control-class, reserved-payload, and address-width rejection;
- checked object, external-range, and forwarding arithmetic;
- public rejection of `non_value` and every heap-control form;
- stale attachment epochs, live-edge retirement refusal, quiescent reuse, and
  terminal epoch exhaustion; and
- the same `u64` encoding under a modeled narrower-pointer backend.

The packet contains no `unsafe` block. Focused Clippy runs with warnings denied.

## Remaining blockers

The exact partition is conditional on facts owned by later V0 lanes:

- the root and edge authority must prove quiescence before an owner slot is
  retired or reused;
- native frames, side exits, re-entry, public structural borrows, and detached
  handles must not retain a raw word across an invalidated epoch;
- `RegionSet` must validate a direct address as a live object boundary before
  dereference;
- each object kind still needs its exact payload layout and trace-slot map; and
- a real safe `ProcessHeap` backend must exercise the 32-bit fallback on a
  target with an installed standard library.

None of these missing facts changes the demonstrated bit arithmetic. Any one
of them can still stop production integration. The first constructor must not
move until all V0 authority blockers are closed.
