# Bit-level binary / sub-binary representation

> **Status (bit-binary chunks 1-5 landed).** The representation, the
> match/construct interp wiring, the type-test/size BIFs, and the ETF
> `BIT_BINARY_EXT` round-trip + sub-byte consumer audit have all shipped
> as discrete commits (`feat(term): Repr::BitBinary variant`,
> `feat(interp): binary match/builder produce sub-byte BitBinary`,
> `feat(bif-erlang): bit_size/byte_size/is_bitstring correct for sub-byte`,
> `feat(etf): BIT_BINARY_EXT round-trip`). The landed concrete shape is
> `Boxed::BitBinary(BitBinary)` projected through `ReprView`/`ReprOwned`
> (the `Arc<Boxed>` term model); the `Repr::BitBinary` names used below
> are the conceptual variant names the code's own doc-comments still use.
> `BitExtractError::Unaligned` and `BuildError::Unaligned` are deleted; no
> `bs_*` path can reach `UnsupportedInstruction` on a valid bit-syntax
> input. Fixtures `bin_match_bits`, `bin_construct_bits`,
> `bitstring_predicates`, `bitstring_badarg` are differential-oracle
> green. `binary:encode_hex/decode_hex` (pure-Erlang over the
> `<<Acc/binary-unit:4, N:4>>` construct mechanism) is closed -- the
> mechanism is proven by `bitstring_badarg.erl`. **Sole residual:** a
> committed `json:decode` non-ASCII differential fixture (probed clean in
> isolation; never committed). Chunk 6 (zero-copy send / refc) remains a
> tracked perf follow-on. The migration sequence in Section 5 is retained
> as the as-built record.
>
> This document originally designed (and now records) the `Repr`
> representation, match-state, and GC/refc integration that let DREAM
> represent **non-byte-aligned bitstrings**.

This document designs the `Repr` representation, match-state, and
GC/refc integration needed to let DREAM represent **non-byte-aligned
bitstrings** -- bitstrings whose length (or whose sub-binary offset) is
not a whole number of bytes. Before this work every such value surfaced
as `InterpError::UnsupportedInstruction`. Removing that floor unblocked a
named cluster of v0.6 items (see Section 1.3).

This is a substrate prerequisite, not an opcode-by-opcode bug. The
bit-extraction *math* is already correct and bit-granular (Section 1.1);
the single missing piece is a `Term`/`Repr` shape that can *carry* a
sub-byte result. Get the representation right and the per-opcode work
collapses to "stop returning `Unaligned`, return the new repr."

Related:
- `docs/crates/dreamvm-term.md` -- `Repr` shape + the Deferred note this
  doc retires.
- `docs/crates/dreamvm-interp.md` -- the `bs_*` opcode arms.
- `docs/process/coverage-status.md` -- binary opcode
  coverage table.
- `docs/process/backlog.md` *Term representation* -- the "Bit-level
  binary / sub-binary representation" and "Refc-binary repr" entries
  this doc plans.
- `docs/decisions/0004-identity-types-live-in-erly-symbols.md` -- the
  boundary check (Section 3.4: binary repr is DREAM-side).

---

## 1. Current state

### 1.1 What DREAM has today

DREAM's binary value is `Repr::Binary(Arc<[u8]>)` (arc B, 2026-07-02; was
`Vec<u8>` at the time this doc was written) -- a byte-granular buffer refc-shared
across process copies (`crates/dreamvm-term/src/term.rs`, the `Binary` variant).
Sub-byte bitstrings are `Repr::BitBinary` (also `Arc<[u8]>` + bit offset/len, chunks
1-5 landed -- see the Status note above). The 1.x baseline below is the PRE-BitBinary,
PRE-arc-B snapshot; for current state see `docs/crates/dreamvm-term.md` +
`docs/perf/experiments/arc-b-refc-binaries.md`. There was **no** sub-binary, no bit
offset, no bit length, no
sharing of backing storage between binaries, and no refcount: every
binary owns its bytes outright.

The bit-syntax machinery, however, is already bit-granular *internally*:

- **Match side** -- `BinaryMatchContext`
  (`crates/dreamvm-term/src/match_context.rs`) holds
  `base: Arc<[u8]>`, `bit_pos: usize`, `bit_len: usize`. It reads
  fields MSB-first at arbitrary bit offsets (`bit_at`,
  `read_big_endian`, `read_little_endian`, `peek_byte`). `get_integer`,
  `get_float`, `get_utf{8,16,32}`, `match_eq`, `match_bytes`, `skip`
  all operate correctly at sub-byte offsets. This is the direct
  analogue of OTP's `ErlSubBits` flagged as a match context
  (`erl_bits.h:60` `struct erl_sub_bits`, `start`/`end` bit offsets over
  a base). It is already carried as `Repr::MatchContext(Box<...>)`, an
  internal (non-BEAM) `Repr` variant.

- **Construct side** -- `BinaryBuilder`
  (`crates/dreamvm-term/src/binary_builder.rs`) accumulates bits
  MSB-first into a `Vec<u8>` + `bit_len: usize`, packing sub-byte
  fields across byte boundaries exactly as BEAM does (`push_bit`,
  `push_big_endian`, `push_little_endian`).

Both sides do the bit math right. The **only** failure is
materialising a sub-byte *result* into a `Repr` that cannot hold one.

### 1.2 The exact chokepoints

There are precisely **two** sites in the whole crate where a correct
bit-level computation is thrown away because `Repr::Binary` is
byte-granular:

1. **Match extraction** --
   `BinaryMatchContext::slice_bytes`
   (`match_context.rs`, ~line 680):
   ```rust
   fn slice_bytes(&self, start_bit, num_bits) -> Result<Vec<u8>, BitExtractError> {
       if !start_bit.is_multiple_of(8) || !num_bits.is_multiple_of(8) {
           return Err(BitExtractError::Unaligned);
       }
       ...
   }
   ```
   This is the source of every `Unaligned` on the match side.
   `get_binary` and `get_tail` are its only callers.

2. **Construct finish** --
   `BinaryBuilder::finish`
   (`binary_builder.rs`, ~line 405):
   ```rust
   pub fn finish(self) -> Result<Term, BuildError> {
       if !self.bit_len.is_multiple_of(8) {
           return Err(BuildError::Unaligned);
       }
       Ok(Term::binary(self.bytes))
   }
   ```
   This is the source of every `Unaligned` on the construct side.

Everything downstream is plumbing that converts those two error
variants into `InterpError::UnsupportedInstruction`. The interp arms
(`crates/dreamvm-interp/src/dispatch/binary.rs`) that translate
`BitExtractError::Unaligned` / `BuildError::Unaligned` to
`UnsupportedInstruction`:

| Site (binary.rs) | Opcode | Path |
| --- | --- | --- |
| `run_command` `Binary` arm | `bs_match` (182) | sub-binary field |
| `run_command` `GetTail` arm | `bs_match` (182) | folded tail |
| `get_tail` | `bs_get_tail` (165) | standalone tail |
| `get_binary2` | `bs_get_binary2` (119) | fixed/all sub-binary |
| `create_bin` -> `finish_build_error` | `bs_create_bin` (177) | sub-byte result |

The UTF-`{8,16,32}` and integer/float `Unaligned` arms in the same
file are `unreachable!()` (those reads never byte-slice). `bs_get_utf*`
/ `bs_get_float2` / unaligned `bs_get_integer2` are already correct at
sub-byte *positions* -- they only return integers/floats, never a
sub-binary, so they do not hit either chokepoint. They appear in the
backlog's affected list because a sub-binary *tail* in the same match
(`<<_:3, X/binary>>`) makes the whole clause unrepresentable, not
because the codepoint read itself fails.

`bs_get_position` / `bs_set_position` already round-trip a bit position
(`Term::int(pos)`), unaffected by the repr.

### 1.3 What this unblocks (v0.6 items)

- **Unaligned `bs_match` / `bs_get_binary2` / `bs_get_tail`** -- any
  clause binding a sub-byte binary tail, e.g.
  `<<Flags:3, Payload/bitstring>>`.
- **Unaligned `bs_create_bin`** -- constructing a sub-byte bitstring
  value, e.g. `<<1:1>>`, `<<X:3, Y:5, Z:2>>`.
- **`binary:encode_hex/decode_hex`** (backlog: CONTINGENT) -- pure
  Erlang using bit-syntax comprehensions; crashes on the bit-level path.
- **`json:decode` non-ASCII** (backlog: CONTINGENT) -- the `json`
  module is pure-Erlang bit-syntax; any non-ASCII failure manifests as
  a bit-syntax interpreter gap, which is this repr.
- **`Inspect.Reference` / non-ASCII inspect codepaths** -- Elixir's
  inspect protocol round-trips through bitstring construction.
- **`is_bitstring/1` vs `is_binary/1`** -- these agree *today* only
  because no sub-byte value exists. Once one can, `is_binary/1` must
  return `false` for a sub-byte bitstring while `is_bitstring/1` returns
  `true` (`crates/dreamvm-bif-erlang/src/type_tests.rs`).
- **`bit_size/1`, `byte_size/1`, `split_binary/2`** -- must report and
  slice bit-accurate sizes (`stdlib.rs`).
- **Refc-binary repr** (separate backlog entry) -- *physically the same
  rework*: a sub-binary that shares backing bytes without copying is
  exactly the structure that gives send-without-copy. Section 3 designs
  one repr that serves both.

---

## 2. The OTP model (authority)

OTP rewrote its bitstring representation in OTP 28 ("magic bitstrings").
The current model has **three** on-heap shapes plus one logical role,
all in `erts/emulator/beam/erl_bits.h`:

1. **`ErlHeapBits`** (`erl_bits.h:152`) -- a small bitstring stored
   inline on the process heap:
   ```c
   typedef struct erl_heap_bits {
       Eterm thing_word;   /* HEAP_BITS_SUBTAG */
       Uint  size;         /* size in BITS */
       Eterm data[1];      /* inline data */
   } ErlHeapBits;
   ```
   Note `size` is in **bits**, not bytes -- a heap bitstring is already
   bit-granular. This is the "small binary, owned inline" case.

2. **`BinRef`** (`erl_bits.h:135`) -- an off-heap handle to a
   refcounted `Binary`:
   ```c
   typedef struct bin_ref {
       Eterm   thing_word;  /* BIN_REF_SUBTAG */
       Binary *val;         /* the refcounted blob */
       struct erl_off_heap_header *next;
   } BinRef;
   ```
   "These can only be referred to by sub-bitstrings, and should never be
   exposed to the user" (`erl_bits.h:131`). It is the shared-backing-
   store anchor: the refcount lives on the `Binary`.

3. **`ErlSubBits`** (`erl_bits.h:60`) -- a *view* into a base, defined by
   bit offsets:
   ```c
   typedef struct erl_sub_bits {
       Eterm thing_word;   /* SUB_BITS_SUBTAG */
       UWord base_flags;   /* base pointer + 2 flag bits */
       Uint  start;        /* start offset in BITS */
       Uint  end;          /* end offset in BITS */
       Eterm orig;         /* tagged ptr to BinRef or ErlHeapBits */
   } ErlSubBits;
   ```
   The bitstring size is `end - start` bits (`bitstring_size`,
   `erl_bits.h:52`). `ErlSubBits` plays **two** roles, distinguished by
   the `MUTABLE` flag bit (`erl_bits.h:84`,
   `ERL_SUB_BITS_FLAGS_MATCH_CONTEXT`):
   - **flags == 0**: a normal user-visible **sub-bitstring** term
     (offset + bit length over `orig`).
   - **flags == MUTABLE**: a **match context** (`erts_bs_start_match_3`
     builds one, `erl_bits.c:81`); `start` advances as fields are read.

The match buffer is therefore the *same struct* as a sub-binary, just
with a mutable cursor flag -- which is exactly DREAM's situation:
`BinaryMatchContext` already is a `(base, start, end)` triple. The
extraction BIFs take an `ErlSubBits*` and read `num_bits` from
`sb->start`, returning `THE_NON_VALUE` when `sb->end - sb->start <
num_bits` (`erts_bs_get_integer_2`, `erl_bits.h:224`).

**Minimal set DREAM needs for v0.6.** DREAM does not need OTP's exact
heap layout (DREAM is not NaN-boxed; `Term` is an enum). It needs the
two *observable* capabilities:

1. A bitstring value that carries a **bit length** (so `<<1:1>>` and a
   3-bit tail are representable and `bit_size/1` is exact).
2. A bitstring value that is a **bit-offset view** over shared backing
   bytes (so sub-binary extraction shares storage, and -- the same
   mechanism -- send-without-copy becomes possible).

OTP fuses (1) and (2) into `ErlSubBits` + `BinRef` + `ErlHeapBits`.
DREAM can fuse them into a single Rust variant (Section 3).

---

## 3. Proposed representation

### 3.1 The variant

Add one new `Repr` variant; keep `Repr::Binary(Vec<u8>)` as the
byte-aligned, owned fast path.

```rust
/// A bitstring view: a bit-granular window over shared backing bytes.
///
/// Covers OTP's ErlSubBits (a bit-offset/bit-length view) and BinRef
/// (the shared, refcounted backing store) fused into one term. A
/// byte-aligned, whole-byte value continues to use Repr::Binary; this
/// variant is reached only for genuinely sub-byte values or zero-copy
/// sub-binary views.
BitBinary(BitBinary),
```

```rust
/// A bit-granular bitstring: `bit_len` significant bits starting at
/// `bit_offset` within `data`. The backing bytes are shared via Arc,
/// so sub-binaries and message sends alias storage without copying.
#[derive(Clone)]
pub struct BitBinary {
    /// Shared backing bytes. Bits are numbered MSB-first within each
    /// byte (BEAM bit order). Arc gives refc semantics for free.
    data: Arc<[u8]>,
    /// First significant bit, measured from the MSB of data[0].
    /// OTP's ErlSubBits.start.
    bit_offset: u64,
    /// Number of significant bits. OTP's (end - start).
    bit_len: u64,
}
```

Rationale for each field:

- **`Arc<[u8]>`** is already the backing type `BinaryMatchContext`
  uses, so a match context and the sub-binaries it spawns share storage
  with zero new machinery. `Arc`'s atomic refcount *is* the refc-binary
  semantic (it answers the separate "Refc-binary repr" backlog item):
  send-to-N clones the `Arc` header, not the bytes.
- **`bit_offset` + `bit_len` as `u64`** mirrors OTP's `Uint start/end`.
  `u64` (not `usize`) keeps the type identical across 32/64-bit and
  matches the `MAX_BITS = 1 << 48` cap already in `binary_builder.rs`.
- **No separate `BinRef`/`ErlHeapBits` split.** OTP splits small-inline
  from off-heap because its heap is a flat word array with NaN-boxing
  constraints. DREAM's `Term` is a boxed enum; `Arc<[u8]>` already
  handles both "small" (short slice) and "shared" (cloned Arc) without a
  type-level split. Adding the split would be a costume (simplicity.md:
  single-user abstraction). If a future heap-layout/perf pass needs the
  small-inline optimisation, it is an additive change behind a
  benchmark (ADR 0009 territory), not a v0.6 correctness requirement.

### 3.2 Construction invariant (canonicalisation)

The load-bearing invariant: **`Repr::BitBinary` is constructed only
when the value is genuinely not representable as `Repr::Binary`.** A
byte-aligned, whole-byte, offset-0 value is always `Repr::Binary`.

This is enforced at a single constructor, analogous to how
`Term::bigint` demotes to `Int` when it fits (`term.rs`):

```rust
impl Term {
    /// Construct a bitstring term from a bit-granular view, demoting to
    /// the byte-aligned `Repr::Binary` fast path when the view is a
    /// whole number of bytes aligned to a byte boundary.
    pub fn bitstring(data: Arc<[u8]>, bit_offset: u64, bit_len: u64) -> Term {
        if bit_offset % 8 == 0 && bit_len % 8 == 0 {
            let start = (bit_offset / 8) as usize;
            let end = start + (bit_len / 8) as usize;
            Term(Repr::Binary(data[start..end].to_vec()))
        } else {
            Term(Repr::BitBinary(BitBinary { data, bit_offset, bit_len }))
        }
    }
}
```

Why demote eagerly (mirrors the bigint decision in `term.rs`):

- **`Eq` / `Ord` / `Hash` stay sound.** Two equal bitstrings must have
  one canonical `Repr`. Without demotion `<<"ab">>` could be either
  `Binary([97,98])` or `BitBinary{..,16}`, and the derived/again-manual
  `PartialEq` would have to special-case cross-variant equality on every
  comparison -- the same trap the bigint normalisation avoids.
- **The hot path stays cheap.** Acceptance-path binaries (HTTP, JSON,
  ETF, ETS keys) remain `Repr::Binary` with no Arc, no offset math.
- **Existing `Repr::Binary` consumers are unaffected** unless they
  *want* sub-byte support (they pattern-match `Repr::Binary` and now
  also need a `Repr::BitBinary` arm only where a bitstring can flow --
  see Section 5 migration).

Trade-off accepted: demotion copies the byte-aligned slice out of the
shared `Arc` (`data[start..end].to_vec()`), so a byte-aligned
*sub-binary* does not share storage. That is the correctness-first
choice for v0.6; the zero-copy byte-aligned sub-binary is the
refc-binary perf item and can later relax this by letting `Repr::Binary`
itself carry an `Arc` slice (Section 6, follow-on). The canonical-repr
invariant does not change when that lands.

### 3.3 Match-state design

`BinaryMatchContext` already *is* the match-state and already carries
`(Arc<[u8]> base, usize bit_pos, usize bit_len)` -- structurally
identical to OTP's `ErlSubBits` match context. **No new match-state type
is needed.** The only changes:

1. `BinaryMatchContext` gains a `bit_base_offset` (or the existing
   `base`/`bit_pos` already absolutely-address bits, so a context built
   *from a `BitBinary`* must seed `bit_pos = source.bit_offset` and
   `bit_len = source.bit_offset + source.bit_len`). `from_bytes` stays;
   add `from_bitstring(&BitBinary)`.

2. `slice_bytes` is replaced by `slice_bits` returning a view, not a
   `Vec`:
   ```rust
   fn slice_bits(&self, start_bit, num_bits) -> (Arc<[u8]>, u64, u64) {
       (Arc::clone(&self.base), start_bit as u64, num_bits as u64)
   }
   ```
   `get_binary` / `get_tail` then call
   `Term::bitstring(base, start, num_bits)` -- which demotes to
   `Repr::Binary` for the common byte-aligned case (so existing
   byte-aligned fixtures are byte-for-byte unchanged) and produces a
   `Repr::BitBinary` only for a genuine sub-byte slice. `BitExtractError::Unaligned`
   is **deleted** -- it can no longer arise.

The "commit on success" discipline in `dispatch/binary.rs` (run against
a clone, write back on full match) is untouched: the cursor model does
not change, only what `get_binary`/`get_tail` return.

### 3.4 erly boundary (ADR 0004)

Binary representation is **DREAM-side**, not an `erly-symbols` identity
type. ADR 0004 reserves `erly-symbols` for *identity* primitives (atom,
pid, ref, port, node name); a bitstring is a *value*, not an identity.
`Repr::Binary` already lives in `dreamvm-term` with no erly wrapping,
and `BinaryMatchContext` / `BinaryBuilder` are DREAM-owned. `BitBinary`
joins them in `dreamvm-term`. No erly type is forked or wrapped. (For
contrast: `AtomIndex` *wraps* `erly_symbols::AtomId`; there is no
erly bitstring type to wrap, and inventing one would be the fork ADR
0004 forbids.)

### 3.5 GC / refc integration

- **Refc by `Arc`.** `BitBinary.data: Arc<[u8]>` carries an atomic
  refcount. Cloning a `Term` clones the `Arc` header (cheap); dropping
  the last reference frees the bytes. DREAM's GC visits `Repr` variants
  structurally; `BitBinary` has no embedded `Term` children (it is a
  leaf, like `Binary`), so the GC treats it as a leaf and the `Arc`
  drop handles reclamation. This is the same shape as `Repr::Resource`
  (a leaf holding a refcounted handle) -- no structural descent, no new
  trace hook.
- **No `unsafe`.** `Arc<[u8]>` + index arithmetic is safe Rust; ADR
  0009 (unsafe behind a feature gate with benchmark evidence) is not
  engaged. OTP's pointer-tagged `base_flags` trick is a NaN-box
  optimisation DREAM does not replicate.
- **Send semantics.** Inter-process send currently deep-copies
  `Repr::Binary` bytes. A `BitBinary` send clones the `Arc` -- shared,
  not copied. This is *additive*: pure-BEAM observable behaviour is
  identical (binaries are immutable), but the 10MB-broadcast churn the
  backlog flags as the Phoenix cost disappears for bitstring sends.
  Note this only helps values that are *already* `BitBinary`; the
  byte-aligned `Repr::Binary` fast path still copies on send until the
  follow-on in Section 6 lets `Repr::Binary` carry an `Arc` slice too.

---

## 4. Per-opcode enablement map

For each affected opcode: what the new repr enables, and the per-opcode
work. All sites are in `crates/dreamvm-interp/src/dispatch/binary.rs`
unless noted; the extraction primitives are in `match_context.rs`.

| Opcode | Today | With `BitBinary` | Per-opcode work |
| --- | --- | --- | --- |
| `bs_start_match3/4` (start_match) | builds ctx from `Repr::Binary` only | also build from `Repr::BitBinary` | add a `BitBinary` arm to `start_match`; seed `bit_pos`/`bit_len` from the view via `from_bitstring`. `as_binary()` must also accept a byte-aligned `BitBinary`. |
| `bs_match` Binary cmd | `Unaligned` -> `UnsupportedInstruction` | sub-byte sub-binary bound | `run_command` `Binary` arm: drop the `Unaligned` error arm (now unreachable); `get_binary` returns a `BitBinary`/`Binary` directly. |
| `bs_match` GetTail cmd | `Unaligned` -> `UnsupportedInstruction` | sub-byte tail bound | same: drop the `Unaligned` arm; `get_tail` returns the canonical repr. |
| `bs_get_binary2` (get_binary2) | `Unaligned` -> `UnsupportedInstruction` | sub-byte fixed/all sub-binary | drop the `Unaligned` arm; `flags` still layout-only (no signed for binary). |
| `bs_get_tail` (get_tail) | `Unaligned` -> `UnsupportedInstruction` | sub-byte tail | drop the `Unaligned` arm. |
| `bs_get_integer2` (unaligned) | already correct at sub-byte *pos*; blocked only when the clause also binds a sub-byte tail | clause now fully representable | **no change to integer extraction**; it is unblocked transitively by the tail/binary arms. |
| `bs_get_utf{8,16,32}` | already correct at sub-byte pos | clause fully representable | no change to the codepoint read; unblocked transitively. |
| `bs_get_float2` | already correct at sub-byte pos | clause fully representable | no change; unblocked transitively. |
| `bs_create_bin` (create_bin) | `BuildError::Unaligned` -> `UnsupportedInstruction` | sub-byte result value | `BinaryBuilder::finish` returns `Term::bitstring(self.bytes.into(), 0, self.bit_len)`; demotes to `Binary` when byte-aligned. Delete `BuildError::Unaligned`. `finish_build_error` loses its `Unaligned` arm. |
| `bs_get_position` / `bs_set_position` | round-trips a bit position | unchanged | none -- the cursor model is unchanged. |
| `bs_match_string`, `bs_skip_bits2`, `bs_test_tail2`, `bs_skip_utf*` | already bit-correct | unchanged | none. |

Type-test and size BIFs (`crates/dreamvm-bif-erlang/`):

| BIF | Work |
| --- | --- |
| `is_binary/1` (`type_tests.rs`) | must return `false` for `Repr::BitBinary` (sub-byte); `true` only for `Binary` (and a byte-aligned `BitBinary`, which the canonical-repr invariant forbids from existing). |
| `is_bitstring/1` (`type_tests.rs`) | `true` for both `Binary` and `BitBinary`. |
| `bit_size/1` (`stdlib.rs`) | `BitBinary` -> `bit_len`; `Binary` -> `len*8`. |
| `byte_size/1` (`stdlib.rs`) | `BitBinary` -> `bit_len.div_ceil(8)` (OTP `NBYTES`). |
| `split_binary/2` (`stdlib.rs`) | a split point that lands mid-byte must produce `BitBinary` halves (OTP `split_binary` is byte-positioned, so this stays byte-aligned today; revisit only if `bitstring`-positioned split is needed). |

---

## 5. Migration sequence

Each chunk is one cohesive, individually-green commit per
`docs/process/loop.md` chunk granularity, lands a real `.beam` fixture
per ADR 0008, and keeps the workspace `just preflight`-green. Ordering
respects the dependency chain: repr -> match -> construct -> BIFs ->
zero-copy.

The differential oracle (ADR 0008) for each chunk compiles the named
`.erl` against the `mise.toml`-pinned OTP (29.0.1) and compares DREAM's
result term against live `erl` on the same input. Fixtures live in
`crates/dreamvm-test-fixtures/sources/`.

### Chunk 1 -- the repr + canonical constructor (term-only)

- Add `Repr::BitBinary(BitBinary)` and the `BitBinary` struct to
  `dreamvm-term`.
- Add `Term::bitstring(data, bit_offset, bit_len)` with the eager
  byte-aligned demotion (Section 3.2).
- Implement `Eq`/`Ord`/`Hash`/`Debug`/`Display` for `BitBinary`
  consistent with `=:=` and BEAM term order (binaries rank 10; a
  bitstring compares by content then bit length -- cite
  `utils.c` `cmp_term` bitstring case). `Display` mirrors OTP
  `<<b0,b1,...,Last:N>>` for a sub-byte tail
  (`erl_printf_term.c` `write_binary_body`).
- `as_binary()` returns `Some` for a byte-aligned `BitBinary` too (it
  cannot exist post-demotion, but the accessor stays total).
- No interp wiring yet; no behaviour change (nothing constructs a
  `BitBinary`).
- **DoD:** unit tests for the constructor demotion + ordering. No
  fixture (no observable bytecode path yet).

### Chunk 2 -- match side returns bit views

- `match_context.rs`: replace `slice_bytes` with `slice_bits`; add
  `from_bitstring`. `get_binary` / `get_tail` return
  `Term::bitstring(...)`. **Delete `BitExtractError::Unaligned`.**
- `dispatch/binary.rs`: drop every `BitExtractError::Unaligned` arm in
  `run_command` (Binary, GetTail), `get_tail`, `get_binary2`; add a
  `BitBinary` arm to `start_match` so a sub-binary can be re-matched.
- **Fixture:** `bin_match_bits.erl` -- clauses
  `<<Tag:3, Rest/bitstring>>`, `<<_:1, Payload/bitstring>>`,
  re-matching a sub-byte tail (`<<A:2, B:2, T/bitstring>>` then
  matching `T`). Returns terms the oracle compares (bit_size of the
  tail, re-matched fields).
- **DoD:** oracle green on the new fixture; existing `bin_match.beam`
  oracle unchanged (byte-aligned still demotes to `Binary`).

### Chunk 3 -- construct side returns bit results

- `binary_builder.rs`: `finish` returns
  `Term::bitstring(self.bytes.into(), 0, self.bit_len)`. **Delete
  `BuildError::Unaligned`.**
- `dispatch/binary.rs`: `finish_build_error` loses the `Unaligned` arm.
- **Fixture:** `bin_construct_bits.erl` -- `<<1:1>>`, `<<X:3, Y:5,
  Z:2>>` (sub-byte total), `<<Bin/binary, F:1>>` (append a bit to a
  binary). Oracle compares the resulting `bit_size` + a `bitstring`
  re-match of the value.
- **DoD:** oracle green; existing `bin_construct.beam` (byte-aligned)
  unchanged.

### Chunk 4 -- the type-test + size BIFs

- `type_tests.rs`: `is_binary/1` returns `false` for `BitBinary`;
  `is_bitstring/1` returns `true` for both.
- `stdlib.rs`: `bit_size/1`, `byte_size/1` handle `BitBinary`. Audit
  `binary:referenced_byte_size/1` (already byte-size-correct).
- **Fixture:** `bitstring_predicates.erl` -- `is_binary(<<1:1>>)`,
  `is_bitstring(<<1:1>>)`, `bit_size(<<X:3>>)`,
  `byte_size(<<X:3>>)`, against byte-aligned controls.
- **DoD:** oracle green. This is the chunk that closes
  `encode_hex/decode_hex` and the `json:decode` non-ASCII CONTINGENT
  items -- add a `json` non-ASCII decode fixture here or as a
  follow-on `.beam` once the bit path is proven.

### Chunk 5 -- audit the `Repr::Binary` consumer surface

- Sweep every `match ... Repr::Binary` / `as_binary()` site that a
  bitstring can now reach (ETF encode, ETS keys, `Display`,
  `term_to_binary`, send): each must either accept a byte-aligned
  `BitBinary` (none exist post-demotion, so most are no-ops) or raise
  `badarg` for a genuine sub-byte value where OTP does (e.g.
  `binary_to_list/1` on a non-byte bitstring is `badarg`).
- **Fixture:** `bitstring_badarg.erl` -- `binary_to_list(<<1:1>>)`,
  `binary_to_atom(<<1:1>>)` expecting `badarg` (oracle compares the
  exception class+reason).
- **DoD:** oracle green; no `UnsupportedInstruction` reachable from any
  bit-syntax path. Backlog *Term representation* bit-level entry closes.

### Chunk 6 (follow-on, separate backlog item) -- zero-copy send / refc

- Let `Repr::Binary` itself carry an `Arc<[u8]>` slice (or fold the
  byte-aligned case into `BitBinary` with a fast accessor) so
  byte-aligned sub-binaries and large-binary sends share storage. This
  is the "Refc-binary repr" backlog item; it is a perf change behind a
  criterion benchmark (the Phoenix broadcast workload), gated like any
  perf work, and does **not** change the canonical-repr invariant or any
  observable BEAM semantic.
- **DoD:** criterion benchmark shows the send-copy elimination on the
  broadcast workload; differential oracle unchanged (behaviour-neutral).

Chunks 1-5 are the correctness substrate and clear the backlog blocker.
Chunk 6 is the perf follow-on and is tracked separately.

---

## 6. BEAM-compat invariants

These must hold at every chunk; the differential oracle (ADR 0008) is
the enforcement.

- **Bit-exact extraction.** A field read at any bit offset must match C
  BEAM bit-for-bit. The math is already correct (`match_context.rs`);
  the repr change must not perturb it. MSB-first bit numbering within a
  byte is BEAM's order (`erl_bits.c`).
- **Endianness + signedness (`bs_get_integer2`).** `little` reverses
  *bytes* for fields >= 8 bits and is a no-op below 8 bits (matching
  OTP's `num_bits <= 8` path); `signed` applies two's-complement sign
  extension from the top bit (`MAYBE_SIGN_EXTEND`, `erl_bits.c:160`).
  Already implemented; unchanged by this rework.
- **Sub-binary sharing is unobservable.** Whether a sub-binary shares
  backing bytes or copies them is invisible to pure-BEAM code (binaries
  are immutable). DREAM may share (`Arc`) or copy freely; it must never
  let sharing change a *value*. `referenced_byte_size/1` is the one BIF
  that can observe sharing; it currently returns own-size (correct for
  a copy; revisit if the zero-copy follow-on makes a sub-binary point
  into a larger backing store).
- **`split_binary/2` stays byte-positioned.** OTP's `split_binary`
  takes a *byte* position and `badarg`s out of range
  (`stdlib.rs`, already correct). It produces byte-aligned halves; the
  repr change does not alter it unless a `bitstring`-positioned variant
  is later needed.
- **Canonical repr.** A byte-aligned, whole-byte, offset-0 bitstring is
  *always* `Repr::Binary`, never `Repr::BitBinary`. This is the
  `Eq`/`Ord`/`Hash` soundness invariant (Section 3.2) and the reason
  every existing byte-aligned fixture stays byte-for-byte unchanged.
- **`is_binary` vs `is_bitstring` divergence is the *point*.** Today
  they agree because no sub-byte value exists; after this rework they
  must diverge exactly as OTP's `is_binary_1` / `is_bitstring_1`
  (`erl_bif_op.c:195,209`) do. A test that asserts they still agree on a
  sub-byte input is asserting the *bug*.
- **No silent divergence.** If any `bs_*` path still cannot represent a
  value, it must `badarg` where OTP `badarg`s, never silently return
  wrong bytes and never (post-Chunk 5) reach `UnsupportedInstruction`
  on a valid bit-syntax input.
