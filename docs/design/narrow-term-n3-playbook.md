# Narrow-`Term` N3 implementation playbook (the tagged-word flip)

Status: Ready for implementation
Date: 2026-06-12
Governs: ADR 0013 chunk N3 (amends ADR 0009 for `dreamvm-term`)
Audience: the implementor who flips `Term` from the boxed `Repr` enum
to a tagged `u64`. Read this end-to-end before touching `term.rs`.

This is the unsafe-kernel chunk and the single biggest remaining perf
lever (fib 125x, sieve 1513x today -> ADR 0013 target ~1.5x). N0 (box
the rare variants, 56 -> 32 bytes), N1 (constructor pre-pass), and N2
(the dense node-index table + `PackedWord` pid/port packing) have
LANDED. N3 consumes all three.

The playbook covers: the exact bit layout, the `tagged.rs` unsafe
kernel API, the Clone/Drop decision, the fix-list strategy for the
remaining `Repr::` sites, the golden-vector freeze + oracle plan, the
sequencing/atomicity question, the measurement gate, and the rollback
story.

---

## 0. The one decision that shapes everything: projection, not rewrite

The headline strategic call (justified in full in section 5): **N3 keeps
the `Repr` enum as a borrowed *projection view*, not as the storage.**

`Term` becomes `struct Term(u64)`. The ~7800 `Repr::`-pattern sites
across the workspace continue to match on a `Repr`-shaped value obtained
through a new accessor `term.view()` (or by-value `term.into_repr_owned()`
for the consume sites). The storage flips; the match surface does not.
This bounds the blast radius of the *flip itself* to `dreamvm-term`,
exactly as ADR 0013's "isolate the flip to `term.rs`" mitigation
promised, while honoring the simplicity discipline's reader-cost
constraint (8000 hand-edited match arms is a worse design than one
projection type).

Everything below assumes this projection model. Section 5 argues it
against the accessor-conversion alternative and explains the residual
work it does *not* eliminate.

---

## 1. The exact bit layout

`Term` is a single `u64`. Heap payloads are `repr(C)`/`Box`-allocated
and therefore at least 8-byte aligned, so the low 3 bits are a primary
tag. DREAM uses a 3-bit primary tag (OTP uses a 2-bit primary + nested
4/6-bit immediate sub-tags; DREAM flattens the common immediates into
the 3-bit primary because a `u64` host word has the room and a single
3-bit mask is one ALU op on the dispatch hot path).

### 1.1 Primary tag table (low 3 bits = `word & 0b111`)

| tag `[2:0]` | name | the remaining 61 bits `[63:3]` |
|-------------|------|--------------------------------|
| `0b000` | **boxed** | `*const Boxed` with the tag masked off. Heap payload: bignum, float, tuple, map (flat + HAMT), binary, bitstring, fun, resource, **ref**, **boxed-pid/port fallback**, match-context. Mirrors OTP `TAG_PRIMARY_BOXED` (`erl_term.h:73`, `make_boxed`/`boxed_val` `:201/:213`). |
| `0b001` | **cons** | `*const ConsCell` (a `{head, tail}` = CAR, CDR) with the tag masked off. A separate primary tag so list traversal never reads a header word. Mirrors OTP `TAG_PRIMARY_LIST` (`erl_term.h:72`, `make_list`/`list_val` `:221/:235`: `ptr \| TAG` / `ptr - TAG`). |
| `0b010` | **small int** | bits `[63:3]` are a sign-extended `i61`. Range `[-2^60, 2^60-1]`. Mirrors OTP `_TAG_IMMED1_SMALL` (`erl_term.h:84`, `make_small`/`is_small` `:271/:272`). OTP's small is `i60` (4-bit immed tag); DREAM's is `i61` (3-bit tag) -- *wider*, never narrower, so no integer OTP keeps small is bignum'd by DREAM (ADR 0013 "i61 vs i60" risk; the small/big boundary is not observable to Erlang). |
| `0b011` | **atom** | bits `[63:3]` carry `AtomIndex.packed`'s low 40 bits (24-bit table index + 16-bit generation). Mirrors OTP `_TAG_IMMED2_ATOM` (`erl_term.h:88/300/303`, `make_atom`/`atom_val`). The canonical `erly_symbols::Atom` (`Arc<str>`) is recovered through the atom table -- the lossy-reverse ADR 0004 documents. |
| `0b100` | **pid** | bits `[63:3]` carry N2's `PackedWord` pid layout `{ node_index:24, serial:16, id:21 }` (`node_index.rs:46-48`). Mirrors OTP `_TAG_IMMED1_PID` (`erl_term.h:81/658`). Pids whose fields overflow box as a `0b000` boxed `Pid` (N2's `pack_pid` returns `None`). |
| `0b101` | **port** | bits `[63:3]` carry N2's `PackedWord` port layout `{ node_index:24, id:37 }`. Mirrors OTP `_TAG_IMMED1_PORT` (`erl_term.h:82/696`). Overflow boxes. |
| `0b110` | **special immediate** | a 3-bit secondary tag in bits `[5:3]` selects `nil` (`[]`), `non_value` (the `THE_NON_VALUE` sentinel), and reserves room for future hot literals. Mirrors OTP's nested `IMMED2` (`_TAG_IMMED2_NIL` `erl_term.h:90`, `THE_NON_VALUE` `:375`). See 1.4. |
| `0b111` | reserved | future immediates (e.g. a small-float fast-path in the reserved space if a float-bound workload ever appears; ADR 0013 N4). Constructing or projecting a `0b111` word is a `panic!` invariant violation until claimed. |

The `node_index` width is 24 bits *because* it is the node-name atom's
table index (`AtomIndex` `INDEX_BITS = 24`, ADR 0013 section 2). N2
already proved the pack/unpack round-trips (`node_index.rs` tests).

### 1.2 Constants (define once in `tagged.rs`)

```text
TAG_BITS:    u32 = 3
TAG_MASK:    u64 = 0b111
PTR_MASK:    u64 = !0b111            // = 0xFFFF_FFFF_FFFF_FFF8

TAG_BOXED:   u64 = 0b000
TAG_CONS:    u64 = 0b001
TAG_SMALL:   u64 = 0b010
TAG_ATOM:    u64 = 0b011
TAG_PID:     u64 = 0b100
TAG_PORT:    u64 = 0b101
TAG_SPECIAL: u64 = 0b110
// 0b111 reserved

// secondary tag for TAG_SPECIAL, in bits [5:3]
SPECIAL_SUBTAG_SHIFT: u32 = 3
SPECIAL_NIL:         u64 = 0  // word = (0 << 3) | TAG_SPECIAL = 0b110     = 6
SPECIAL_NON_VALUE:   u64 = 1  // word = (1 << 3) | TAG_SPECIAL = 0b01_110  = 14
```

### 1.3 Immediate encodings (the exact bit ops)

Small int (`i61`):
```text
encode:  ((n as u64) << 3) | TAG_SMALL          // n in [-2^60, 2^60-1]
decode:  (word as i64) >> 3                      // ARITHMETIC shift => sign-extends
range check (must box as BigInt if it fails):
         let lo = -(1i64 << 60); let hi = (1i64 << 60) - 1;
         (lo..=hi).contains(&n)
```
The arithmetic right shift `(word as i64) >> 3` sign-extends, mirroring
OTP `_unchecked_signed_val` (`erl_term.h:280`: `((Sint)(x)) >> _TAG_IMMED1_SIZE`).

Atom (packed index, 40 bits, fits trivially in 61):
```text
encode:  (atom_index.packed_low40() << 3) | TAG_ATOM
decode:  AtomIndex::from_packed_low40((word >> 3) & ((1<<40)-1))
```
`AtomIndex` already stores the 24-bit index + 16-bit generation as a
`u64` (`atom_index.rs`). N3 adds a `packed_low40()` accessor and a
`from_packed_low40()` reconstructor on `AtomIndex` if not already
present; the `Arc<str>` is recovered via the atom table on the
projection's lossy-reverse path. **Note:** `Term::atom()` (the
table-bypass constructor) packs `index=0, generation=UNTABLED_GEN`
(`term.rs:803`); that pattern round-trips through the immediate
unchanged (it is just 40 bits), and the projection's `Atom` recovery
must preserve the `UNTABLED_GEN` sentinel for `dreamvm-types::classify`.

Pid / port (N2's `PackedWord`, 61-bit payload, high 3 bits guaranteed
zero by `node_index.rs`):
```text
pid  encode:  (packed.bits() << 3) | TAG_PID
pid  decode:  PackedWord::from_bits((word & PTR_MASK) >> 3)   // then table.unpack_pid
port encode:  (packed.bits() << 3) | TAG_PORT
port decode:  PackedWord::from_bits((word & PTR_MASK) >> 3)   // then table.unpack_port
```
`PackedWord::bits()` is documented (`node_index.rs:100`) to keep the
high 3 bits clear precisely so this shift-or has no overlap. The
boxed-fallback pid/port (when `pack_pid`/`pack_port` return `None`)
is a `0b000` boxed `Pid`/`Port` payload, identical-comparing to the
immediate form via the canonical `erly_symbols` identity (ADR 0013's
"boxed and immediate pid for the same identity compare/print/encode
identically" requirement -- a mandated oracle case, section 6.4).

### 1.4 `nil` and `non_value`

```text
NIL       word = (SPECIAL_NIL << 3)       | TAG_SPECIAL  = 0b110       = 6
NON_VALUE word = (SPECIAL_NON_VALUE << 3) | TAG_SPECIAL  = 0b01_110    = 14
```
`Term::NON_VALUE` (`term.rs:770`) becomes `Term(NON_VALUE_WORD)`.
`Term::is_non_value()` becomes `self.0 == NON_VALUE_WORD` -- a single
compare, replacing the `matches!` (and matching OTP `is_non_value`,
`erl_term.h:380`: `(x) == THE_NON_VALUE`). `nil()` becomes
`Term(NIL_WORD)`; `is_list()` becomes `word == NIL_WORD || tag == TAG_CONS`.

### 1.5 The boxed-header scheme

A `0b000` word points to a heap `Boxed`-prefixed payload. The first
field of every boxed payload is a discriminant (OTP's
`TAG_PRIMARY_HEADER` boxed-object model, `erl_term.h:74/309`; OTP's
header subtags are `POS_BIG`/`NEG_BIG`/`FLOAT`/`REF`/`FUN`/`MAP`/
`HEAP_BITS`/`SUB_BITS` etc., `erl_term.h:155-168`). DREAM does *not*
need bit-packed header arities (OTP packs heap-cell counts because its
GC walks a flat heap; DREAM's boxed payloads are owned Rust values
behind the pointer). The minimal faithful design:

```text
#[repr(C)]
struct Boxed {
    tag: BoxTag,          // a u8/u16 discriminant, the "header word" analogue
    payload: BoxPayload,  // the owned Rust value
}

enum BoxTag {
    BigInt, Float, Tuple, Map, HamtMap, Binary, BitBinary,
    Fun, Resource, Ref, Pid, Port, MatchContext,
}
```

`BoxPayload` is exactly the set of types the N0 enum already boxes:
`NumBigInt`, `f64`, `Vec<Term>`, `SortedMap`, `imbl::HashMap<Term,Term>`,
`Vec<u8>`, `BitBinary`, `FunClosure`, `ResourceRef`, `Ref`, `Pid`,
`Port`, `BinaryMatchContext`. **N3 changes no payload type** -- every one
is the identical owned value the N0 enum holds today. This is the
load-bearing simplification: N3 is a *storage* flip (where the
discriminant lives: inline in the word vs. in a heap header), not a
*payload* redesign.

Allocation: `Box::into_raw(Box::new(Boxed { tag, payload }))`, address
tagged via Strict Provenance (section 2). Dealloc: `Box::from_raw` on
the masked pointer. The `Boxed` allocation *is* a single `Box`, so there
is exactly one heap allocation per boxed term -- the same allocation
count as the N0 enum (which boxed each rare variant once). No extra
indirection vs N0 except for `Float`/`Pid`/`Port`, which N0 kept inline
and N3 boxes; that is the explicit N4 perf-guard target (section 7).

`Float` boxed is the deliberate ADR 0013 call (DREAM is integer-bound,
boxing float costs nothing on the named workloads, and it dodges
NaN-boxing). `factorial` (bignum-bound, currently 0.68x *faster* than C
BEAM) is the one workload at risk from boxed `BigInt` indirection -- N4
benches it explicitly.

---

## 2. The `tagged.rs` unsafe kernel

### 2.1 Posture and module shape

ADR 0013 section 4 amends ADR 0009 for this crate. The change:

- `crates/dreamvm-term/Cargo.toml` `[lints] workspace = true` currently
  inherits `[workspace.lints.rust] unsafe_code = "forbid"`
  (`Cargo.toml:344-345`). N3 overrides it *for this crate only*:
  ```toml
  [lints.rust]
  unsafe_code = "deny"   # was: workspace forbid; relaxed per ADR 0013 section 4
  ```
  The workspace default stays `forbid`; only `dreamvm-term` relaxes to
  `deny`, and only the one module re-allows.
- The crate root (`lib.rs`) gains, near `mod term;`:
  ```rust
  #[allow(unsafe_code)]
  mod tagged;
  ```
  `tagged.rs` is the *only* module in the workspace permitted `unsafe`
  blocks. Every `unsafe` operation on a `Term` word lives here behind a
  safe wrapper; `term.rs` and all downstream crates call only the safe
  surface and never write `unsafe`.

This is the "narrow, audited, per-crate forbid->deny + one allow-module"
posture ADR 0013 establishes as DREAM's sanctioned pattern for
unavoidable `unsafe`.

### 2.2 The unsafe primitives (the entire `unsafe` surface)

`tagged.rs` exposes these functions. Every `unsafe fn` carries a
`# Safety` contract; every public-to-the-crate fn is *safe* (the unsafe
is internal).

Immediate tag/untag (no `unsafe` -- pure bit ops, but live here for
locality):
```rust
fn tag_of(w: u64) -> u64                      // w & TAG_MASK
fn small_encode(n: i64) -> Option<u64>        // range-checked
fn small_decode(w: u64) -> i64                // (w as i64) >> 3
fn atom_encode(packed40: u64) -> u64
fn atom_decode(w: u64) -> u64
fn pid_encode/port_encode(packed: PackedWord) -> u64
fn pid_decode/port_decode(w: u64) -> PackedWord
const NIL_WORD / NON_VALUE_WORD
```

The pointer primitives -- the actual `unsafe`, with Strict Provenance:

```rust
/// Tag a box pointer into a `0b000` word. SAFE op: only OR-s a known-zero
/// low-bit region of a valid owning pointer; `map_addr` preserves provenance.
fn box_tag(p: *mut Boxed) -> u64 {
    p.map_addr(|a| a | (TAG_BOXED as usize)) as u64
}
fn cons_tag(p: *mut ConsCell) -> u64 {
    p.map_addr(|a| a | (TAG_CONS as usize)) as u64
}

/// Recover the box pointer from a `0b000` word.
/// # Safety
/// `w` MUST be a `0b000`-tagged word produced by `box_alloc` from a live,
/// not-yet-freed allocation whose provenance was exposed. Term's Drop is
/// the only freer; the caller guarantees the allocation is alive.
unsafe fn box_ptr(w: u64) -> *mut Boxed {
    core::ptr::with_exposed_provenance_mut((w & PTR_MASK) as usize)
}
unsafe fn cons_ptr(w: u64) -> *mut ConsCell { /* same, TAG_CONS */ }

/// Allocate a boxed payload, expose provenance, return the tagged word.
fn box_alloc(b: Boxed) -> u64 {
    let p = Box::into_raw(Box::new(b));
    p.expose_provenance();           // make box_ptr's recovery sound
    box_tag(p)
}
fn cons_alloc(head: Term, tail: Term) -> u64 { /* same, ConsCell */ }

/// Free a boxed/cons word. # Safety: `w` is a live boxed/cons word,
/// called exactly once (Drop), never used after.
unsafe fn box_dealloc(w: u64) { drop(Box::from_raw(box_ptr(w))); }
unsafe fn cons_dealloc(w: u64) -> (Term, Term) {
    let cell = Box::from_raw(cons_ptr(w)); (cell.head, cell.tail)
}

/// Borrow a boxed/cons payload. # Safety: `w` is a live boxed/cons word;
/// the returned ref must not outlive the owning Term.
unsafe fn box_ref<'a>(w: u64) -> &'a Boxed { &*box_ptr(w) }
unsafe fn cons_ref<'a>(w: u64) -> &'a ConsCell { &*cons_ptr(w) }
```

**Strict Provenance discipline (the subtlest risk, ADR 0013).** The
rule: never `ptr as usize | tag` then `(word & !MASK) as *mut T` -- that
is provenance-losing and Miri-flagged. Use:
- `p.map_addr(|a| a | tag)` to tag (provenance-preserving address edit),
- `p.expose_provenance()` at allocation,
- `core::ptr::with_exposed_provenance_mut(addr)` to recover.

This is the exposed-provenance variant, the only sound way to round-trip
a pointer through a `u64` that is *also* doing arithmetic (the tag).
`with_addr` (non-exposed) is unavailable because the recovery site
(`box_ptr`) has no live ancestor pointer to copy provenance from -- the
word came out of a register file, not from the allocating pointer. The
toolchain is pinned at 1.92 (Strict Provenance stable since 1.84;
`expose_provenance`/`with_exposed_provenance_mut` stable since 1.84). CI
runs `cargo +nightly miri test -p dreamvm-term` to validate (6.2).

The `ConsCell` struct:
```rust
#[repr(C)]
struct ConsCell { head: Term, tail: Term }   // CAR, CDR -- 16 bytes, 8-aligned
```

### 2.3 The safe wrapper surface `term.rs` uses

`term.rs` never calls the `unsafe fn`s directly; it calls a safe facade
that `tagged.rs` exports. The facade is the projection's foundation:

```rust
// in tagged.rs, all SAFE (the unsafe is internal + contracts discharged)
pub(crate) fn classify(w: u64) -> Tag                 // {Boxed,Cons,Small,Atom,Pid,Port,Nil,NonValue}
pub(crate) fn view(w: u64) -> ReprView<'_>            // the projection -- section 5
pub(crate) fn drop_word(w: u64)                       // the Drop body -- section 3
pub(crate) fn clone_word(w: u64) -> u64               // the Clone body -- section 3
```

---

## 3. The `Clone` / `Drop` story (decided)

### 3.1 `Clone`: deep clone of owned payloads, refcount where the payload already refcounts. No semantic change from N0.

**Decision: N3 preserves N0's ownership model exactly. `Term: Clone`
deep-clones the boxed/cons payload; it does NOT introduce term-level
refcounting.** Reasoning:

- OTP copies terms between process heaps (`copy_struct`); a BEAM term has
  *copy* semantics across the send boundary, not shared-refcount
  semantics. DREAM's current `Term: Clone` already models this (the N0
  `Clone` impl, `term.rs:3446`, deep-clones cons spines and boxed
  payloads, while `BitBinary`/`Resource` clone the inner `Arc` header --
  the refc-binary / refc-resource semantic OTP also has). N3 keeps this
  byte-for-byte: the payloads are unchanged (1.5), so their clone
  behavior is unchanged. A `Term` clone is: immediate -> copy the word
  (now a true word copy, the fib lever); cons -> deep-clone the spine
  iteratively (3.3); boxed -> `box_alloc(box_ref(w).clone())`, which
  clones the inner payload (and `Arc`-payloads like `BitBinary`/
  `Resource` bump their refcount inside their own `Clone`, as today).
- Introducing term-level refcounting (an `Arc<ConsCell>` model) is
  **rejected**: it changes observable ownership (mutation-through-shared
  would alias), complicates the future C4 arena (which wants
  bump-allocation + pointer-identity GC, not refcounts), and is a
  different design than OTP's copying heap. The arena (C4, separate
  ADR-0009 gate) is where cons-cell sharing is reconsidered, with the GC
  owning lifetime -- not N3.

The win N3 banks is *not* "clone got cheaper for lists" (it did not --
list clone is still O(spine)); it is "**immediate clone became a word
copy**" -- the measured 100%-of-fib-clones-are-`Int`-clones cost (ADR
0013 context) collapses to a register move, because a `0b010` word has
no owned payload and `clone_word` returns it verbatim.

### 3.2 `Term` cannot be `Copy` (and must not be), but immediates clone as a move.

`Term` owns heap payloads (boxed/cons), so it has a non-trivial `Drop`
and therefore cannot be `#[derive(Copy)]`. That is correct and
unchanged from N0. The fib win does *not* require `Term: Copy`; it
requires that `clone()` of an immediate be a branch-and-copy with no
allocation and no drop glue, and that `drop()` of an immediate be a
branch-and-return. Both hold:

```rust
impl Clone for Term {
    fn clone(&self) -> Self {
        Term(tagged::clone_word(self.0))   // immediate: returns self.0; boxed/cons: deep
    }
}
impl Drop for Term {
    fn drop(&mut self) { tagged::drop_word(self.0); }
}
```

`clone_word`/`drop_word` branch on `tag_of(w)`: immediates (`Small`,
`Atom`, `Pid`, `Port`, `Special`) are a single predictable branch that
returns / no-ops. The compiler inlines this; for an `Int`-heavy loop the
branch predicts perfectly and the body is a `mov`. This is the
data-movement tax the wide enum's unconditional `matches!`/`match`
imposed, gone.

### 3.3 `Drop` keeps the iterative cons-spine walk (mandatory).

The N0 `Drop` (`term.rs:1359`) walks long cons spines iteratively to
avoid stack overflow on a million-element list. **N3 must preserve this
exactly** -- a recursive `Box::from_raw` drop would blow the stack the
same way a recursive `Box<(Term,Term)>` drop would. The N3 `drop_word`
for a cons:

```rust
pub(crate) fn drop_word(w: u64) {
    match tag_of(w) {
        TAG_BOXED => unsafe { box_dealloc(w) },     // single payload; its own Drop runs
        TAG_CONS  => {
            // iterative spine walk (mirrors N0 term.rs:1366-1380)
            let mut cur = w;
            while tag_of(cur) == TAG_CONS {
                // SAFETY: cur is a live cons word; dealloc takes ownership once.
                let (head, tail) = unsafe { cons_dealloc(cur) };
                drop(head);                 // head depth = element nesting, shallow
                let next = tail.0;
                core::mem::forget(tail);    // we took its word; don't double-free
                cur = next;
            }
            drop_word(cur);                 // terminal (Nil/improper/boxed) -- not a cons
        }
        _ => {}                             // immediate: no-op (the fib/dispatch win)
    }
}
```

The `mem::forget(tail)` after extracting its word is the N3 analogue of
N0's `mem::replace(&mut tail.0, Repr::Nil)`: it prevents the tail
`Term`'s own `Drop` from running (which would double-free), since
`drop_word`'s loop now owns that word. The `Clone` cons path mirrors
N0's iterative collect-heads-then-fold (`term.rs:3469-3484`) to avoid
recursive clone stack overflow, rebuilt against `cons_alloc`.

### 3.4 GC interaction.

The GC (`dreamvm-gc`) today treats a `Term` as an opaque owned value and
relies on `Clone`/`Drop` for root materialization + liveness (ADR 0013
context: it deep-clones list spines into roots, O(K) liveness). N3 does
**not** change the GC's contract -- `Term` is still an owned value with
the same `Clone`/`Drop` semantics; the GC keeps working unchanged
because the projection preserves every accessor it uses. The *GC
optimization* (record cons addresses instead of deep-cloning, O(1)
pointer-identity liveness) is the **C4 follow-on** (separate ADR-0009
`unsafe-arena` gate), which N3 *enables* by making the cons pointer a
tagged `0b001` word but does not itself implement. N3's job is the
representation; C4's job is to exploit it. Keep them separate (ADR 0013
roadmap).

One N3-local GC note: any GC code that pattern-matches `Repr::Cons` to
walk a spine must go through `view()`/`into_repr_owned()` like every
other consumer (section 5); the `Repr::` count includes the 2 sites in
`dreamvm-gc`.

---

## 4. (reserved -- the per-variant disposition is folded into sections 1 and 3)

---

## 5. The fix-list strategy: `Repr`-shaped projection (Option A), decided

### 5.1 The numbers

`rg "Repr::" crates/ -g '!crates/dreamvm-term/**'` reports ~8460
code-level lines across ~40 crates (the top of the histogram:
`dreamvm-bif-erlang` 48 files, `dreamvm-sched` 36, `dreamvm` 19,
`dreamvm-bif-crypto` 18, ... down the workspace; ~7840 of those lines
are pattern-shaped, `Repr::X(...) =>` / `matches!`). Inside
`dreamvm-term` there are ~600 more. These split into two kinds:

1. **Construction** -- `Term(Repr::Cons(Box::new((h, t))))`,
   `Term(Repr::Int(n))`, `Term(Repr::Tuple(Box::new(v))))`, etc. N1
   routed *some* construction through `Term::int()`/`cons()`/... but a
   large residue still writes `Term(Repr::X(...))` inline (e.g.
   `dreamvm-interp/src/lib.rs:102,107,1750,1765,2186,...`). These are
   straightforward: each becomes the constructor call.
2. **Inspection** -- `match &t.0 { Repr::Int(n) => ..., Repr::Cons(c) =>
   ..., ... }` and `matches!(t.0, Repr::Atom(_))`. These are the bulk
   (~7800 of the pattern-shaped lines) and the ones N1 deliberately left
   ("N1 converted construction but not multi-arm matches").

### 5.2 The decision: keep `Repr` as a borrowed projection view.

**Option A (projection) is adopted; Option B (convert every site to an
accessor call) is rejected.**

`Term` stores a `u64`. The `Repr` *enum is kept*, but redefined as a
**borrowed view** produced on demand:

```rust
// the projection: a Repr whose heap-backed arms borrow the Term's payload
pub enum ReprView<'a> {
    Int(i64),
    BigInt(&'a NumBigInt),
    Float(f64),
    Atom(AtomIndex),
    Ref(&'a Ref),
    Fun(&'a FunClosure),
    Port(Port),                 // immediate or boxed -- recovered by value via the node table
    Resource(&'a ResourceRef),
    Pid(Pid),
    Tuple(&'a [Term]),
    Map(&'a SortedMap),
    HamtMap(&'a imbl::HashMap<Term, Term>),
    Nil,
    Cons(&'a Term, &'a Term),   // CAR, CDR borrowed from the ConsCell
    Binary(&'a [u8]),
    BitBinary(&'a BitBinary),
    NonValue,
    MatchContext(&'a BinaryMatchContext),
}

impl Term {
    pub fn view(&self) -> ReprView<'_> { tagged::view(self.0) }   // the hot accessor
}
```

`tagged::view(w)` branches on `tag_of(w)`: immediates decode inline
(`Int(small_decode(w))`, `Atom(atom_decode...)`); boxed/cons deref the
payload (`box_ref`/`cons_ref`) and borrow it. (Immediate pid/port are
recovered by value through the node-index table -- they cannot be
borrowed because there is no stored `Pid`/`Port`; this is the one place
the projection yields by value rather than by reference, and it requires
`view()` to reach the node table, see 5.4.) **Every existing `match
&t.0 { Repr::X => }` becomes `match t.view() { ReprView::X => }`** -- a
near-mechanical token rename (`&t.0` -> `t.view()`, `Repr::` ->
`ReprView::`), preserving the match arm structure, the bindings, and the
reader's mental model. The construction sites convert to constructors
(the N1 surface, extended where N1 left gaps).

Why projection beats per-site accessor conversion:

- **Reader-cost (the simplicity discipline's central constraint).** A
  reader of `dreamvm-bif-lists` who today reads `match &t.0 { Repr::Cons
  (c) => walk(&c.0, &c.1), Repr::Nil => done, _ => badarg }` keeps that
  exact shape with `ReprView`. Converting to
  `if let Some((h, tl)) = t.as_cons() { ... } else if t.is_nil() { ... }
  else { badarg }` is strictly worse: it linearizes a match into an
  if-else chain, loses exhaustiveness checking, and multiplies the
  diff's blast radius across 8000 sites and 40 crates. That is the
  "convert each to accessor calls" cost the mandate flags, and it is the
  wrong trade.
- **Exhaustiveness is retained.** `ReprView` is a real enum; the
  compiler still enforces that a `match t.view()` covers every arm. An
  accessor-call rewrite throws this away (the safety net that catches a
  forgotten variant when a new term shape lands).
- **Blast radius of the flip stays in `term.rs`/`tagged.rs`.** With
  projection, the ~8000 downstream sites change *once* (the
  `&t.0`->`t.view()` rename), and that rename is a single
  scripted-then-reviewed pass, not 8000 hand-designed accessor choices.
  This is precisely ADR 0013's "isolate the flip to `term.rs`" promise,
  delivered.

What projection does *not* eliminate (be honest about residual work):

- **Construction sites still convert** (Option A is about *inspection*;
  construction always goes through constructors -- there is no
  `Term(u64)`-literal a BIF author should write). N1 did most; N3
  finishes the residue. This is the smaller half.
- **Mutation-in-place sites.** A few sites take `&mut` into a payload
  (e.g. `match &mut t.0 { Repr::Tuple(v) => v.push(...) }`). Projection
  needs a `view_mut()` returning a `ReprViewMut<'_>` with `&mut`
  payload borrows for these. Audit them (`rg "&mut .*\.0"` + `match
  &mut`) -- they are rare; most "mutation" already rebuilds a new Term.
- **`into_repr()` by-value consumers.** `term.rs:756` `into_repr()`
  moves the `Repr` out by value (used where a consumer wants to *own*
  the payload, e.g. to avoid a clone). The projection equivalent is
  `into_repr_owned() -> ReprOwned` (an owned-payload enum, the
  by-value sibling of `ReprView`) that `cons_dealloc`/`box_dealloc`s the
  word and yields owned payloads. Audit `into_repr()` callers (small
  set) and route them here.

### 5.3 Mechanical conversion procedure (per downstream crate)

1. `rg -n "Repr::" <crate>` -- list the sites.
2. Construction (`Term(Repr::X(...))` / `Repr::X(...)` as a value):
   replace with the `Term::x(...)` constructor (extend the constructor
   surface in `term.rs` for any variant N1 missed -- e.g. add
   `Term::tuple(Vec<Term>)`, `Term::cons(h, t)` if not present).
3. Inspection (`match &t.0`, `matches!(t.0, ...)`, `if let Repr::X`):
   `&t.0` -> `t.view()`, `Repr::` -> `ReprView::`, `&mut t.0` ->
   `t.view_mut()` / `ReprViewMut::`. The `matches!(self.0, Repr::X(_))`
   inside the `is_*` predicates in `term.rs` itself stay internal (they
   read `classify(self.0)` instead).
4. `into_repr()` callers -> `into_repr_owned()`.
5. `cargo build -p <crate>` green, then `cargo test -p <crate>`.

Do this crate-by-crate *after* the `term.rs` flip compiles against a
projection that still answers every arm -- see sequencing (section 8).

### 5.4 The one wrinkle: pid/port projection needs the node table.

A `0b100`/`0b101` word holds only the packed `{node_index, ...}`; the
canonical `Pid`/`Port` is reconstructed by recovering the node `Atom` +
`creation` from the `NodeIndexTable` (N2 `unpack_pid`/`unpack_port`).
The table is a per-node runtime singleton; `dreamvm-term` (foundation
tier) holds no runtime state. Two options, decide at impl:

- **(preferred) Thread the table through the hot accessors that need it.**
  `view()` returns `ReprView` with pid/port *deferred* (a `PidImm(PackedWord)`
  arm carrying the raw packed word), and a separate `Term::as_pid(&self,
  table: &NodeIndexTable) -> Option<Pid>` does the table-backed recovery.
  Most `match` sites only need to *know it is a pid* (`is_pid`,
  ordering rank), not the full canonical value -- those read the packed
  word directly. Only the sites that materialize a canonical `Pid`
  (`pid_to_list`, ETF encode, `~p`) reach the table, and those already
  have a runtime context to pass it. This keeps `view()` table-free on
  the hot path.
- **(rejected) Store a thread-local table.** Foundation-tier global
  mutable state is an anti-pattern (ADR 0002 tier discipline) and breaks
  the multi-scheduler model. Do not.

This wrinkle is pid/port-specific; every other arm projects without a
table. Ordering/equality/hash for immediate pids/ports operate on the
packed word + table-recovered identity exactly as N2's `unpack_*`
defines, and the oracle (6.4) pins boxed-vs-immediate equivalence.

---

## 6. The oracle + verification plan

The gating bar for the whole ADR is the full ADR-0008 differential pass:
every committed `.beam` fixture must produce byte-identical result
terms, ordering, equality, hash, `~p`/`~w`, and ETF before and after N3.
On top of that, N3 adds a *frozen golden-vector property oracle* and
*Miri*. Three layers:

### 6.1 The frozen golden-vector oracle (freeze NOW, pre-N3)

This is the linchpin that makes the flip *provably* semantics-preserving.
**Land it as a preparatory commit on the N0 enum, before any N3 code.**

A golden vector is `(term_builder, expected_bytes)` where the bytes are
the *current N0 enum's* observable encodings of a curated term corpus:
- `Debug` / `Display` (`~p`) string,
- `~w` string (if a separate writer exists; else `Display`),
- ETF wire bytes (`erly-etf` encode),
- a stable `Hash` value (via a fixed-seed hasher),
- pairwise `Ord` (`cmp`) and `Eq` results within the corpus.

The corpus must exercise every arm and every documented edge:
- small ints across the `i61` boundary (`2^59 .. 2^61`, +/-, the
  `[-2^60, 2^60-1]` exact edges) -- the ADR's "small/big boundary" case;
- bignums just inside/outside `i64` and just inside/outside `i61`;
- floats incl. `-0.0`, `NaN` bit patterns, subnormals (the `Eq`-on-bits
  and `Ord` tie-break contract, `term.rs:2867`/`3499`);
- atoms incl. the `UNTABLED_GEN` table-bypass atom (`term.rs:803`),
  lexicographic-order pairs, the table-index-vs-string-order case
  (`term.rs:5073`);
- nil, deep proper lists (>1e6 elements for the spine-overflow Drop/
  Clone/Hash/Eq paths), improper lists;
- tuples (empty, large), flat maps at the 32-entry boundary, HAMT maps,
  the flat-vs-HAMT cross-equality case (`term.rs:2914`);
- refs (1..5 id-words), the trailing-zero-stripping `=:=` case;
- **immediate pid/port AND their boxed-fallback twins for the same
  identity** (1.3 -- the mandated "compare/print/encode identically"
  case), local + remote (dense node index);
- binaries, sub-byte bitstrings, the byte-aligned-demotes-to-Binary
  canonical-repr invariant (`term.rs:1199`);
- funs (local + external, the kind-driven `=:=` and ordering,
  `term.rs:2889`);
- resources (identity `=:=`);
- `non_value`.

Capture the golden bytes by running the corpus through the N0 build and
serializing to a committed fixture
(`crates/dreamvm-term/tests/golden/term_golden.bin` + a manifest). Then
a property test (`proptest` is already a dev-dep, `Cargo.toml:16`)
asserts the N3 build reproduces every golden byte. A divergence is a
hard test failure naming the corpus entry + the format. This is ADR
0009 section 6's "differential property tests across both paths" applied
against a *frozen* oracle rather than a live dual build (ADR 0013
section 4's substitution).

Augment with generative proptest: random `Term` trees built through the
constructor surface, asserting `cmp`/`eq`/`hash`/ETF-roundtrip
invariants (`a == b => hash(a) == hash(b)`, `cmp(a,b)==Equal <=> a==b`,
`decode(encode(t)) == t`) -- these run on *both* N0 (before) and N3
(after) and must agree.

### 6.2 Miri in CI

Add a CI matrix entry: `cargo +nightly miri test -p dreamvm-term`. Miri
validates the Strict-Provenance discipline in `tagged.rs` (it flags any
provenance-losing int->ptr round-trip, use-after-free in the cons/box
dealloc paths, and the `mem::forget` ownership dance in the iterative
Drop). This is the soundness check the type system cannot give for the
unsafe kernel. Miri is slow; scope it to `dreamvm-term` (the only crate
with `unsafe`), not the workspace. Gate the N3 merge on it.

### 6.3 The ADR-0008 differential pass (the gating bar)

Run the full differential oracle (`cargo xtask` oracle generators + the
`.beam` fixture suite) against pinned OTP 29.0.1 on the N3 build.
Byte-identical result terms, ordering, equality, hash, `~p`/`~w`, ETF.
A bug here is a silent BEAM divergence -- the exact failure class ADR
0008 exists to catch. This is non-negotiable and is the merge gate.

### 6.4 Specific mandated oracle cases (call them out in test names)

- `i61`-boundary smalls print/compare/ETF-encode identically to OTP (OTP
  would bignum some of them; the *value* is identical, so the observable
  is identical -- ADR 0013 "i61 vs i60").
- A boxed-fallback pid and an immediate pid for the *same* identity:
  `cmp == Equal`, `eq`, same `Hash`, same `~p`, same ETF bytes.
- `factorial` fixture: result term byte-identical (the bignum path).

---

## 7. The measurement gate (ADR 0009 evidence requirement)

ADR 0013 entered N3 with N0's measured residual (the "what does the
unsafe buy beyond the safe stepping stone" evidence). N3 closes the loop
by *confirming* the predicted delta:

1. **Before N3** (on the N0 tree): record `scripts/perf-throughput.sh`
   (fib, sieve, ring, gen_server, factorial -- the startup-subtracted
   compute ratios) and `scripts/perf-spawn-rss.sh` (per-idle-proc
   marginal RSS at 10k procs). These are the baselines N3 must beat.
2. **After N3**: re-run both. Expected, per ADR 0013's per-axis wins:
   - **Dispatch (fib):** the dominant cost (100% of fib clones were
     `Int` clones, now register moves) collapses -- expect the largest
     single-chunk fib improvement of the N-series. fib 125x -> a large
     fraction toward parity (paired with the already-banked A1-A3).
   - **Memory (spawn-rss):** `size_of::<Term>()` 32 -> 8. The
     1024-slot X-register file 32kB -> 8kB; the 233-slot young-heap
     floor ~7.5kB -> ~1.9kB (toward OTP's word-faithful ~1.86kB); every
     mailbox/pdict/literal slot shrinks proportionally; pids/ports stop
     carrying an `Arc<str>` each. Expect the 248kB/proc to drop sharply
     toward OTP's 2.4kB.
   - **Sieve:** improves from the narrower cons word + immediate-clone,
     but the *big* sieve win is C4 (arena), gated separately -- N3
     should show partial sieve improvement and *enable* C4's full one.
3. **Regression guard (N4):** `factorial` (currently 0.68x, the one
   workload DREAM wins) must not regress past 0.68x from boxed
   `BigInt`/`Float` indirection. If it does, ADR 0013 N4 reserves the
   `0b111`/special-subtag space for a small-float / inline-smallbig
   fast-path; revisit only if the bench demands it.
4. **Evidence committed.** Per ADR 0009 section 5, the before/after
   numbers go in the N3 commit message body / a scope-doc note, so the
   perf claim is reproducible. `size_of::<Term>() == 8` becomes a
   `const _: () = assert!(...)` in `term.rs` (replacing the N0
   `<= 32` assertion, `term.rs:631`), locking the win in at build time.

---

## 8. Sequencing, atomicity, rollback

### 8.1 Can N3 be incremental, or must it be one atomic commit?

**The `term.rs` representation flip is necessarily atomic; the
downstream conversion is incremental *behind the projection*.** The
sequence:

1. **(prep, separate commit, on N0) Freeze the golden-vector oracle**
   (6.1). Lands green on N0 by construction.
2. **(prep, separate commit) Add the constructor + projection surface as
   a thin shim over the N0 enum.** Define `ReprView`/`ReprViewMut`/
   `ReprOwned`, `Term::view()`/`view_mut()`/`into_repr_owned()`,
   *implemented against the still-boxed N0 enum* (e.g. `view()` matches
   the N0 `Repr` and borrows). Add any missing constructors. This
   compiles and passes on N0 -- the projection API exists before the
   storage changes.
3. **(prep, incremental, many small commits) Convert downstream crates**
   to `view()`/constructors/`view_mut()` *while still on the N0 enum*.
   Each crate's conversion is an independent, individually-green commit
   (`cargo test -p <crate>`). This is the bulk of the line churn and it
   happens with zero `unsafe` and zero representation risk, because the
   projection is still backed by the safe enum. After this phase,
   *nothing outside `dreamvm-term` mentions `Repr::` directly* -- the
   flip's blast radius is now provably contained.
4. **(the flip, one atomic commit, `dreamvm-term` only) Replace storage.**
   `struct Term(u64)`; add `tagged.rs`; reimplement `view()`/`view_mut()`/
   `into_repr_owned()`/`Clone`/`Drop`/`cmp`/`eq`/`hash`/`Display`/ETF
   hooks against the `u64`; relax the lint (2.1); delete the `Repr`
   *enum-as-storage* (the projection enums remain). This single commit is
   where `forbid`->`deny` happens and Miri must pass. It is atomic
   because `Term`'s storage cannot be half-flipped -- every impl in
   `term.rs` reads the same field.
5. **(guard) N4 perf-guard + N5 magic-refs** follow as their own chunks
   (ADR 0013 roadmap).

So: incremental for steps 1-3 (the safe, reviewable bulk), atomic for
step 4 (the unsafe flip, but tiny -- one crate, the projection already
absorbs every consumer). This is strictly better than "one giant
flag-day commit": the risky part is isolated and small, and the
mechanical part is de-risked and reviewable in pieces.

### 8.2 Keeping the tree buildable mid-flip

Steps 1-3 keep the whole workspace green at every commit (the projection
is backed by the N0 enum). Only step 4 is a single non-decomposable
commit, and because steps 1-3 already removed every downstream `Repr::`
reference, step 4 touches only `dreamvm-term` -- the rest of the
workspace builds against the unchanged `view()`/constructor API. Run
`just preflight` on step 4 before merge; it is the full sweep.

### 8.3 Rollback

Steps 1-3 are individually revertable (they are pure refactors on N0).
Step 4 is a single commit: rollback is `git revert` of that one commit,
which restores the N0 enum storage while *keeping* the projection API
(steps 1-3 stay). Because downstream code only ever sees `view()`/
constructors, a revert of step 4 is invisible to every other crate --
they keep compiling. This is the projection model's rollback dividend:
the storage decision is reversible without touching consumers.

### 8.4 In-flight lane interactions (do not overlap)

- **Bit-binary chunks 5/6** (ADR 0013 N3 note): they edit
  `Repr::Binary`/`BitBinary`. Sequence bit-binary chunk 5 *fully before*
  step 4 or *fully after* -- never during. N3's boxed-payload set
  includes `BitBinary` by construction, so an after-N3 chunk 5 works
  against the projection.
- **C6 multi-scheduler** is crate-disjoint (`dreamvm-sched`
  `Environment`, not `Term`) and runs in parallel (ADR 0013 resolved Q5).
  But note `dreamvm-sched` has ~36 `Repr::` files -- its step-3
  conversion must coordinate with any in-flight C6 sched work (shared
  files). Convert `dreamvm-sched` in a quiet window for that crate.
- **No other `Term`-touching chunk** may run concurrent with step 4 (ADR
  0013 "cannot parallelize with any other Term-touching work").

---

## 9. Checklist for the implementor

- [ ] Step 1: golden-vector oracle frozen + committed on N0; passes.
- [ ] Step 2: `ReprView`/`ReprViewMut`/`ReprOwned` + `view()`/`view_mut()`/
      `into_repr_owned()` + constructor gaps, backed by N0 enum; green.
- [ ] Step 3: every downstream crate converted off `Repr::`
      (verify `rg "Repr::" crates/ -g '!crates/dreamvm-term/**'` -> 0);
      each crate's commit green.
- [ ] Step 4 (atomic): `Term(u64)` + `tagged.rs` (Strict Provenance,
      `expose_provenance`/`with_exposed_provenance_mut`, no int->ptr
      casts); `Clone`/`Drop` with iterative cons walk + `mem::forget`
      ownership dance; lint `forbid`->`deny` + `#[allow] mod tagged`;
      `size_of::<Term>() == 8` assertion.
- [ ] Miri: `cargo +nightly miri test -p dreamvm-term` green; CI entry
      added.
- [ ] Golden oracle: N3 reproduces every frozen byte.
- [ ] ADR-0008 differential pass against OTP 29.0.1: byte-identical.
- [ ] `factorial` not regressed past 0.68x (N4 guard).
- [ ] perf-throughput + perf-spawn-rss: before/after recorded in commit
      body; fib + spawn-rss show the predicted improvement.
- [ ] `just preflight` green on step 4.

---

## 10. Summary of decisions (the report-back answers)

- **Bit layout:** 3-bit primary tag in `[2:0]`. `000` boxed, `001` cons,
  `010` small-`i61`, `011` atom (40-bit packed index), `100` pid /
  `101` port (N2's 61-bit `PackedWord`), `110` special (`nil`=6,
  `non_value`=14 via a 3-bit subtag in `[5:3]`), `111` reserved. Boxed
  payloads carry a `BoxTag` discriminant as their header field; every
  payload type is the *identical* owned value N0 already boxes (storage
  flip, not payload redesign).
- **`tagged.rs` API:** safe immediate encode/decode + `box_alloc`/
  `box_dealloc`/`box_ref`, `cons_alloc`/`cons_dealloc`/`cons_ref`,
  `box_tag`/`cons_tag` (map_addr), `box_ptr`/`cons_ptr`
  (with_exposed_provenance_mut), and the safe facade `classify`/`view`/
  `drop_word`/`clone_word`. Unsafe is confined to the deref/dealloc fns
  with `# Safety` contracts; everything `term.rs` calls is safe.
- **Clone/Drop:** deep-clone owned payloads (no term-level refcount --
  OTP copying semantics, C4 owns sharing later); immediates clone as a
  word copy and drop as a no-op (the fib lever); cons spine walked
  *iteratively* in both Drop and Clone to preserve N0's stack-overflow
  guard. GC contract unchanged; C4 exploits the tagged cons pointer
  separately.
- **Fix-list strategy:** Option A, `Repr`-shaped borrowed projection
  (`ReprView`/`view()`), not per-site accessor conversion. Rationale:
  reader-cost + retained exhaustiveness + flip blast-radius contained to
  `term.rs`; the ~8000 inspection sites change once via a mechanical
  `&t.0`->`t.view()` rename, keeping their match structure. Pid/port is
  the one by-value arm (node-table recovery, see 5.4).
- **Golden-vector freeze:** committed *before* N3 on the N0 enum, a
  curated corpus serialized to fixtures (Debug/Display/ETF/Hash/Ord/Eq),
  every arm + every documented edge (i61 boundary, boxed-vs-immediate
  pid, flat-vs-HAMT, float bits, >1e6 spine), replayed as a property
  test on the N3 build; plus generative proptest invariants; plus Miri;
  plus the ADR-0008 differential as the gating bar.
- **Atomic vs incremental:** incremental for the golden freeze +
  projection API + downstream conversion (all safe, on N0, individually
  green), then *one atomic commit* for the `term.rs` storage flip (one
  crate, isolated, Miri-gated). Rollback = `git revert` of that single
  commit; downstream is invisible to it.
