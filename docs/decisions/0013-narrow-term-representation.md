# 0013: Narrow `Term` representation (tagged immediate word)

Status: Proposed
Date: 2026-06-12

## Context

Three independent v0.6 substrate analyses, written on 2026-06-12 by
agents who did not coordinate, converged on a single root cause for
DREAM's perf gaps against C BEAM. They are the evidentiary spine of
this ADR; read them before deciding:

- `docs/process/dispatch-loop-profile-2026-06-12.md` -- **fib 125x**.
  Pure call/recurse, no lists, no spawn, no bignum: it isolates the
  dispatch cost. *Measured* via temporary `AtomicU64` counters driven
  through the real `Vm`: **100% of fib's term clones are `Int` clones**
  -- 10.5 per non-leaf call, 2.5M total for `fib(25)` -- each routed
  through `Term`'s manual `Clone`/`Drop` instead of a register move. The
  doc's conclusion: the 125x is dominated by *data movement*, not
  dispatch shape, and small integers being non-immediate is rank 1.
- `docs/process/list-gc-hotpath-profile-2026-06-12.md` -- **sieve
  1513x** (the ~12x list/GC tax above the 125x baseline). Every cons
  cell is an independent `Box::new` (`Repr::Cons(Box<(Term, Term)>)`,
  `term.rs:498`); GC root materialization *deep-clones* list spines; the
  liveness check is a structural `HashSet<&Term>` walking the spine
  (O(K)) instead of O(1) pointer identity. All of it stems from terms
  being scattered individual boxes rather than living on a contiguous
  arena.
- `docs/process/per-proc-memory-budget-2026-06-12.md` -- **248 kB/idle
  proc vs C BEAM 2.4 kB (~103x)**. Measured `size_of::<Term>() == 56`
  (the wide `Repr` enum: `BigInt`, `Vec<Term>`, `imbl::HashMap`, the
  boxed variants set the size). That 56-byte slot is ~7x OTP's 8-byte
  `Eterm` and multiplies *every* per-process term store: the 1024-slot
  X-register file is `1024 * 56 = 57,344` bytes, the 233-slot young heap
  floor is `233 * 56 = 13,048` bytes, plus mailbox, pdict, and every
  literal operand.

`docs/design/substrate-optimization-roadmap.md` synthesises all three
and names this change **C1** -- the deepest TIER-C item, the one that
"compounds across dispatch + GC + memory at once," and the one it
flags as requiring "its own ADR plus a full ADR-0008 differential
pass." This is that ADR.

### The single convergent fact

> `Term` is a **56-byte boxed enum value** (`#[repr(transparent)]` over
> `Repr`, `term.rs:678`) with a **manual `Clone`** (`term.rs:3335`) and
> a **manual `Drop`** (`term.rs:1248`), not an immediate tagged machine
> word.

The manual `Drop` exists for a real reason -- it walks long cons spines
iteratively to avoid a recursive stack overflow (`term.rs:1255-1269`)
-- but its mere existence has two costs that hit *every* term, including
small integers that own no heap:

1. **It blocks `Copy`.** A type with a `Drop` impl cannot be `Copy`. So
   an `Int(i64)` -- which is morally a register value -- cannot be moved
   by `memcpy`; it must go through `Clone`, and the `Clone` is a `match`
   over ~20 variants (`term.rs:3336`).
2. **It forces drop glue.** Every temporary `Term` that goes out of
   scope runs the `Drop` body's `matches!(self.0, Repr::Cons(_))` check
   (`term.rs:1252`), even when the value is an `Int`.

C BEAM has none of this. A small integer is an immediate tagged word
(`_TAG_IMMED1_SMALL`, `erl_term.h:84`); `make_small`/`is_small` are pure
bit ops (`erl_term.h:271-272`); `+`/`-` on two smalls is `is_both_small`
+ tag-bit ALU with `__builtin_add_overflow`, fully inlined into the
instruction body (`arith_instrs.tab`), zero clones, zero memory traffic.

### The OTP reference model

OTP's `Eterm` is a single machine word with a 2-bit primary tag
(`erl_term.h:70-75`):

| primary tag (2 bits) | meaning |
|----------------------|---------|
| `TAG_PRIMARY_HEADER` (0x0) | boxed-object header on the heap |
| `TAG_PRIMARY_LIST`   (0x1) | the word is a cons pointer (CAR/CDR follow) |
| `TAG_PRIMARY_BOXED`  (0x2) | the word is a pointer to a boxed object |
| `TAG_PRIMARY_IMMED1` (0x3) | the value is inline; sub-tag decides what |

Within `IMMED1` a 4-bit tag (`erl_term.h:79-84`) selects `PID`, `PORT`,
`SMALL`, or a further `IMMED2` escape; `IMMED2` (`erl_term.h:88-90`)
selects `ATOM` and `NIL`. So small int, atom, nil, *local* pid, and
*local* port are all immediate words -- no heap, no indirection. Cons,
tuple, map, bignum, float, and binary are tagged pointers into the
process heap.

The decisive observation for DREAM: **OTP can make a local pid/port
immediate because the node is implicit (the local node) and the pid is
just `id`+`serial` bits.** DREAM's identity types do not share that
shape -- see the constraint below.

### The ADR-0004 constraint (load-bearing)

ADR 0004 ("Identity types live once") forbids forking the identity
types. `dreamvm-term` *wraps* the canonical `erly-symbols` types; it
does not redefine identity. Two facts from the current code shape the
design space:

- `dreamvm_term::AtomIndex` (`atom_index.rs:57`) carries the canonical
  `erly_symbols::Atom` **plus** a packed `u64` (24-bit table index +
  16-bit generation). The packed index is already immediate-friendly
  (it is exactly the in-VM dispatch handle), but the canonical `Atom`
  (`erly_symbols`, an `Arc<str>`) is **not** -- it is a refcounted heap
  pointer.
- `dreamvm_term::Pid`/`Port`/`Ref` (`identity.rs:23,107,143`) wrap
  `erly_symbols::Pid`/`Port`/`Ref`, and `erly_symbols::Pid`
  (`pid.rs:29`) carries `node: Atom` (`Arc<str>`) + `id` + `serial` +
  `creation`. The node atom is a heap pointer, so a DREAM pid is **not**
  a single word the way an OTP local pid is.

Consequence: in DREAM, the genuinely immediate-able BEAM values are
`Int`, `Nil`, and `Atom` (via its 24-bit packed index, with the
canonical `Atom` recoverable through the atom table -- which is exactly
the lossy-reverse direction ADR 0004 already anticipates). `Pid`/`Port`/
`Ref` cannot become tag-bit immediates without first giving them a
word-sized in-VM handle (a node-table index instead of an inline
`Arc<str>` node atom). That is a larger, identity-adjacent change and is
explicitly scoped *out* of this ADR's first cut (see Open questions).

## Decision (proposed)

Replace the 56-byte `#[repr(transparent)] Term(Repr)` enum with a
**tagged-word `Term`**: a single 64-bit value (or a small fixed struct,
see Open questions) where the immediate-able BEAM values are encoded
inline in the word's low/high bits, and every other value is a tagged
pointer to a boxed payload. This mirrors OTP's `Eterm` model adapted to
Rust's pointer provenance rules.

### Tag scheme (proposed; low-bit tagged word)

A **low-bit tagged pointer** is recommended over NaN-boxing (rationale
in Alternatives). Pointers to heap payloads are at least 8-byte aligned,
so the low 3 bits are free to carry a tag. A 3-bit primary tag, mirroring
OTP's split:

| low 3 bits | meaning | payload |
|------------|---------|---------|
| `000` | **boxed** | the word, tag cleared, is a `*` to a boxed payload (bignum, float, tuple, map, binary, fun, resource, pid/port/ref, match-context) |
| `001` | **cons** | the word, tag cleared, is a `*` to a 2-`Term` cons cell |
| `010` | **immediate small int** | remaining 61 bits are a sign-extended `i64` (range narrower than full `i64`; out-of-range integers box as bignum, exactly as OTP `IS_SSMALL` does, `erl_arith.c:336`) |
| `011` | **immediate atom** | remaining bits carry the 24-bit atom table index + 16-bit generation (the existing `AtomIndex.packed` layout, `atom_index.rs:45-55`) |
| `100` | **immediate nil** | the canonical `[]` |
| `101`-`111` | reserved | future immediates (local pid/port if the node-table indirection lands) |

The boxed payload is a heap object whose first word is a header
discriminant (matching OTP's `TAG_PRIMARY_HEADER` boxed-object model):
the rare/large variants (`BigInt`, `Float`, `Tuple`, `Map`, `HamtMap`,
`Binary`, `BitBinary`, `Fun`, `Resource`, `Pid`, `Port`, `Ref`,
`MatchContext`, `NonValue`) live behind the boxed tag. `Float` is boxed
in this scheme because DREAM is not float-heavy (boxing it costs
nothing on the named workloads and avoids the NaN-boxing complexity);
revisit only if a float-bound workload appears.

### `Copy` for immediates -- the dispatch lever

With small int / atom / nil encoded inline and **no owned heap behind
the tag for those cases**, the immediate path needs no destructor. The
design goal is that copying an immediate `Term` is a plain word move.
Two mechanically distinct ways to get there, to be settled at
implementation time:

1. `Term` stays a single `u64`; `Clone` for an immediate is a word copy
   and `Drop` is a no-op for immediates (branch on the tag). The boxed/
   cons tags still own an allocation, so `Term` as a whole still needs a
   `Drop` (to free the box) and therefore still cannot be `Copy` at the
   type level -- but the *immediate* clone/drop collapses to a single
   predictable branch the optimizer can hoist, which is the bulk of the
   125x lever even without literal `Copy`.
2. Split the type: a `Copy` `Imm` word for the hot register/arithmetic
   path, with boxed values reached only through an explicit owning
   handle. This is closer to true `Copy` but a larger interface change.

Recommendation: ship (1) first (it captures the measured win -- the
fib clones are all immediates, so a branch-light immediate clone with
no drop glue *is* the fix) and treat (2) as a later refinement only if
benchmarks show the residual type-level `Drop` still costs.

### erly-symbols identity preserved (ADR 0004)

The narrow `Term` does **not** fork any identity type:

- **Atom**: the immediate-atom word stores the existing
  `AtomIndex.packed` bits (24-bit index + 16-bit generation). The
  canonical `erly_symbols::Atom` is recovered through the atom table on
  the lossy-reverse direction ADR 0004 already documents. Identity
  comparison remains "equal iff the canonical atoms are equal," realized
  in-VM as "equal iff the packed indices are equal" (the existing
  `AtomIndex` contract).
- **Pid/Port/Ref**: in this first cut they are **boxed** (tag `000`),
  with the boxed payload holding the existing `dreamvm_term::Pid`
  wrapper around `erly_symbols::Pid`. No change to identity, ordering,
  ETF encoding, or distribution wire format. The wrapper still wraps;
  the box just relocates where the wrapper lives. Making them immediate
  is a deferred, ADR-0004-coordinated change (Open questions).

This keeps the ADR-0004 invariant intact: identity lives once in
`erly-symbols`, DREAM wraps it, and the narrow encoding is a storage
decision *below* the identity layer -- exactly the "representation is
not identity" split ADR 0004 §"What this does not say" reserves for
DREAM.

### Unsafe surface and the ADR-0009 gate

Tag-bit pointer manipulation is `unsafe` (pointer-to-integer and back,
masking the tag off before deref). Per ADR 0009 this lands behind a
**per-crate Cargo feature gate** (`dreamvm-term/unsafe-narrow-term`, or
similar), default off, with the safe boxed-enum path retained as the
default until criterion evidence (>=20% on a named v0.6 workload) clears
the measurement gate. The unsafe kernel is the smallest possible: the
tag/untag/deref primitives, behind safe constructor/accessor wrappers,
with documented preconditions and Miri coverage (ADR 0009 §6-7).

This is the single largest tension in the proposal: ADR 0009 §"What this
does not say" states the gate "does not lift `#![forbid(unsafe_code)]`
from the foundation crates (`dreamvm-term`, ...) absent a specific
feature gate." This ADR *is* that specific feature gate for
`dreamvm-term`. The maintainer must explicitly bless that the narrow
`Term` is worth introducing the first foundation-tier unsafe path.

## Consequences

### Wins (the levers, per axis, with the evidence they attack)

- **Dispatch (the 125x lever).** Immediate small ints clone as a word
  move with no drop glue. This directly removes the *measured* dominant
  cost: 100% of fib's clones are `Int` clones through manual
  `Clone`/`Drop`. Paired with the localized A1-A3 wins
  (per-instruction `Arc` clone, inline arithmetic, label pre-resolution)
  this is the foundation that makes small-int arithmetic a register
  operation. *Magnitude: the dispatch doc attributes the plurality of
  the 125x to this; exact recovery is measured after A1-A3 bank their
  share.*
- **GC (the sieve lever).** Once cons cells are tagged pointers into a
  per-process arena (the C4 follow-on, ADR-0009-gated separately), GC
  root materialization records addresses instead of deep-cloning spines,
  the liveness check becomes an O(1) pointer-range test instead of a
  structural `HashSet` walk, and `get_list` returns pointers instead of
  cloning. This ADR is the *enabling* change (the tagged-cons-pointer
  representation); the arena itself is C4. *Magnitude: the list/GC doc
  estimates 5x-50x at the cons-allocation layer plus ~7x root-clone
  amplification removed.*
- **Memory (the 7x lever).** `size_of::<Term>()` drops from 56 bytes to
  8 (or 16 with a small struct). The X-register file drops from 57 kB to
  8-16 kB; the 233-slot heap floor drops from 13 kB to ~1.9-3.7 kB
  (toward OTP's word-faithful ~1.86 kB). Every mailbox slot, pdict
  entry, and literal operand shrinks proportionally. *Magnitude: ~7x on
  every per-proc term store; compounds with the item-1/item-3 memory
  reductions.*

### Costs and risks (honest)

- **Workspace-wide blast radius.** `Term` is the foundation type every
  runtime crate depends on (interp, sched, gc, process, every BIF crate,
  the loader, the dist encoder). This is the largest single surface in
  the program. Constructors (`Repr::Int(n)` literals, `Term(Repr::Cons(
  ...))`) are scattered across the workspace and all become
  constructor-function calls. The roadmap classes it "single-file,
  whole-VM" -- it cannot be parallelized with any other `Term`-touching
  work.
- **First foundation-tier `unsafe`.** Pointer tagging needs `unsafe`,
  and `dreamvm-term` is currently `#![forbid(unsafe_code)]`. This
  introduces the first feature-gated unsafe path in a foundation crate
  (ADR 0009 anticipated runtime/GC crates, not the term crate itself).
  Maintenance doubles for the affected paths (safe boxed-enum + unsafe
  tagged-word, both maintained, both CI-tested per ADR 0009 §7).
- **Strict Provenance / Miri.** Rust's pointer model (Strict Provenance,
  stabilizing) requires that a pointer round-tripped through an integer
  preserve provenance. Naive `ptr as usize | tag` then `(word & !MASK)
  as *mut T` is **provenance-losing** and Miri-flagged. The correct
  idiom is `ptr.map_addr(|a| a | tag)` / `ptr.with_addr(word & !MASK)`
  (the `strict_provenance` APIs) so the exposed-pointer dance stays
  sound. This must be designed in from the start, not retrofitted; it is
  the subtlest correctness risk in the change. CI must run `cargo
  +nightly miri test` on the unsafe feature configuration (ADR 0009 §6).
- **The differential-oracle bill (ADR 0008).** Observable term semantics
  -- BEAM total ordering, `=:=`/`==` equality, `Hash`, `~p`/`~w`
  printing, ETF wire encoding, mailbox ordering -- must be **byte-
  identical** before and after. Every committed `.beam` fixture must
  produce the same result terms; the differential oracle against the
  pinned OTP (ADR 0008) is the regression bar. A bug in the
  encode/decode layer is a silent BEAM divergence, the exact failure
  class ADR 0008 exists to catch.
- **Bignum/float boxing churn.** Values that were inline-in-the-enum
  (`Float(f64)`) become boxed. `factorial` (currently 0.68x, *faster*
  than C BEAM, bignum-bound) must not regress from the extra box
  indirection on the bignum path. Bench it explicitly; it is the one
  workload where DREAM currently wins.

## Alternatives considered

### A. NaN-boxing (store non-floats in `f64` NaN bit patterns)

A 64-bit `f64` has 2^51-ish unused NaN payloads; non-float values can be
encoded in them, making `Float` the only "naked" representation and
everything else a tagged NaN. **Rejected as the primary scheme** because:

- DREAM is **not float-heavy** (the named v0.6 workloads -- fib, sieve,
  ring, gen_server, Phoenix -- are integer/list/message-bound). NaN-
  boxing optimizes the float-fast-path at the cost of making *every other
  value* go through NaN-pattern encode/decode. For DREAM the common case
  is the reverse: ints, atoms, conses, pids dominate; floats are rare.
- NaN-boxing still has to carry a GC-managed pointer in the payload bits,
  so it inherits *all* of the Strict-Provenance complexity of the
  tagged-pointer scheme **plus** the f64-bit-pattern bookkeeping. It is
  strictly more complex here for no float upside.
- Low-bit tagging maps cleanly onto OTP's own `Eterm` tag model (2-bit
  primary + nested immediates), keeping DREAM's mental model aligned with
  the reference it must match. NaN-boxing has no OTP analog.

A tagged `u64` (the recommended scheme) gets the same 8-byte width with
a model that fits DREAM's value mix and OTP's design.

### B. Keep the enum, shrink it by boxing the rare large variants

The cheapest partial. The 56-byte width is set by the largest variants
(`BigInt`, `Tuple(Vec<Term>)`, `HamtMap`, the boxed cells). Boxing the
large variants -- `Repr::BigInt(Box<NumBigInt>)`, `Tuple(Box<[Term]>)`
already-ish, `HamtMap(Box<imbl::HashMap>)` -- could drop
`size_of::<Repr>()` toward **16 bytes** (a discriminant + one pointer)
with **no `unsafe`, no provenance concerns, no flag-day**. It is a
mechanical, safe, individually-revertable change.

**It is genuinely attractive as a stepping stone** and is called out as
the recommended cheaper first move (see Migration plan). What it does
*not* buy: it does not make small ints `Copy` (the enum still has a
manual `Drop` for the cons spine, so the dispatch data-movement tax
survives), and it does not enable arena/bump-allocated conses or
pointer-identity GC (the cons cell is still an independent `Box`). It
halves the memory axis (~56->16, recovering most of the 7x heap/X-reg
bloat) without touching dispatch or GC. So: a real, low-risk **down
payment on the memory axis**, not a substitute for the full change on
the dispatch/GC axes.

### C. Per-process arena only, keep the wide enum

Bump-allocate cons cells on an arena (the C4 fix) without narrowing
`Term`. Attacks sieve's allocation layer but leaves the 56-byte width
and the non-immediate small-int dispatch tax untouched. It also needs
`Term` to hold an arena pointer, which is most of the narrow-`Term`
machinery anyway. Rejected as a standalone first step: it solves one
axis and pre-pays the hard part of this ADR without banking the
dispatch/memory wins. C4 is correctly sequenced *after* this ADR in the
roadmap.

## Migration / differential plan

Land incrementally behind the ADR-0009 feature gate, never a flag-day:

1. **(Optional, recommended) Stepping stone -- Alternative B first.**
   Box the rare large variants to drop `size_of::<Repr>()` from 56 to
   ~16 bytes. Safe, mechanical, no ADR friction (it changes no semantics
   and needs no unsafe). Re-run `scripts/perf-spawn-rss.sh` to bank the
   memory-axis win, and re-measure the dispatch/sieve deltas so the full
   narrow-`Term` change is entered knowing the *residual* payoff on each
   axis. This is the maintainer's call (Open questions): it may make the
   full unsafe change unnecessary on the memory axis alone, leaving only
   the dispatch/GC case to justify the unsafe surface.

2. **Introduce the narrow encoding behind `dreamvm-term/
   unsafe-narrow-term`.** The safe boxed-enum stays the default build;
   the narrow tagged-word is the opt-in path with an identical public
   API (ADR 0009 §3 -- enabling the feature changes no signature, no
   trait impl, no observable behaviour beyond performance). Strict-
   Provenance idioms (`with_addr`/`map_addr`) from the first line of the
   unsafe kernel.

3. **Differential pass (ADR 0008) on both configurations.** Run the full
   `.beam` fixture suite + the differential oracle against the pinned
   OTP on *both* the safe and unsafe builds (ADR 0009 §7-8 CI matrix).
   The regression bar: every fixture produces byte-identical result
   terms, identical BEAM ordering/equality/hash, identical `~p`/ETF
   output, identical mailbox order. A shared property-test suite asserts
   the safe and unsafe `Term` paths are byte-equal on identical inputs
   (ADR 0009 §6), plus Miri on the unsafe configuration.

4. **Bank the win, then unlock the follow-ons.** Once the narrow `Term`
   is green on the oracle, the C4 arena (cons cells as tagged pointers
   into a bump arena + reference-based GC roots + pointer-identity
   liveness) builds on the tagged-cons-pointer this ADR establishes,
   under its own ADR-0009 criterion gate.

The unsafe feature gate is **mandatory** (ADR 0009): the safe boxed-enum
path is retained and remains the default until the criterion gate
(>=20% on a named workload) is cleared. If the narrow path never clears
the gate, the safe path stays canonical and the stepping-stone
(Alternative B) is the banked outcome.

## Open questions for the maintainer

These need Daniel's call before implementation starts:

1. **Do the cheaper stepping stone (Alternative B) first?** Boxing the
   rare large `Repr` variants to reach ~16 bytes is safe, mechanical, and
   recovers most of the *memory* axis with zero unsafe and zero
   provenance risk. It may make the full narrow-`Term` change
   memory-unnecessary, narrowing the unsafe justification to the
   dispatch/GC axes alone. Recommendation: **yes, do B first** -- it
   de-risks the decision and bounds the residual payoff. But it is a
   sequencing call with real consequence (it delays the dispatch lever),
   so it is flagged here rather than pre-committed.

2. **Accept the first foundation-tier `unsafe` surface?** This ADR
   introduces `unsafe` into `dreamvm-term`, which ADR 0009 §"What this
   does not say" explicitly carved out as staying `#![forbid(unsafe_
   code)]` absent a specific gate. This is that gate. Blessing it is a
   stewardship decision, not a local one: it sets precedent for unsafe in
   the foundation tier. The mitigations (smallest-possible kernel, Miri,
   safe-default, CI matrix, shared property tests) are ADR-0009 standard,
   but the maintainer must agree the dispatch/GC/memory compounding is
   worth it.

3. **Tagged `u64` vs NaN-boxing -- confirm the call.** This ADR
   recommends a low-bit tagged word (fits DREAM's integer/list-heavy
   mix, maps onto OTP's `Eterm` model, simpler provenance story). The
   maintainer should confirm there is no float-bound workload on the
   v0.6 horizon that would flip the calculus toward NaN-boxing.

4. **Single `u64` or a small struct (`{ u64, ... }`)?** A bare `u64`
   gives the full 7x memory win and true `Copy`-ability for immediates
   but boxes *everything* non-immediate (including pid/port/ref, which
   then cost a deref to compare/print). A 16-byte struct could keep one
   common boxed payload inline. Recommendation: bare `u64`; flagged
   because it interacts with #5.

5. **Sequencing vs the multi-scheduler work (C6).** The
   scheduler-environment decomposition (C6) is crate-disjoint from
   `Term` and runs as a parallel lane. This ADR's change serializes the
   *entire* interp/term lane while it lands (it touches the foundation
   type). The maintainer should confirm the sequencing: bank the
   localized A1-A3 wins first (the roadmap's explicit plan), keep C6
   running in parallel, and land this only after the cheap wins prove how
   much of each gap is data-movement vs. representation.

6. **Promote local pid/port to immediates later (ADR-0004 coordinated)?**
   Out of this ADR's first cut: making `Pid`/`Port` immediate needs a
   word-sized in-VM handle (a node-table index instead of an inline
   `Arc<str>` node atom), which is an identity-adjacent change touching
   `erly-symbols` and ADR 0004. Flagged as a *future* follow-on so the
   maintainer knows the first cut intentionally leaves pids/ports boxed,
   and that closing that gap is a separate, coordinated decision.
