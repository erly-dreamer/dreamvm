# Immediate atoms (term-model) -- design + step-a, 2026-07-10

Lane IA (task #40), wave-5 STRUCTURAL term-model. Three indirect measurements
converged on boxed atoms as the top cross-cutting term cost: the counters row's
`ok` clone/drop, sieve's `tagged::view` + `Term::drop/clone` self-time, and the
`$gen_call` hop churn. This lane established the representation truth FIRST, then
banked the cheap, low-risk construction win (step a), and specifies the
structural change (step b, true immediate atoms) with its adjudications and a
go/no-go recommendation.

DESIGN-FIRST: the design and adjudications precede the code. Step a landed and
is measured; step b is designed, projected, and recommended as its own staged
lane -- NOT implemented here (blast-radius + gate matrix below).

---

## 1. Representation truth (verified against the tree)

**DREAM atoms are ALWAYS boxed. There is no immediate atom form, and no
process-global atom registry.**

- `Term::atom(a: Atom)` (`term.rs:702`) builds `Boxed::Atom(AtomIndex::pack(a,
  0, UNTABLED_GEN))` -- an UNTABLED boxed atom (index 0, generation `0xFFFF`).
  Under the default `unsafe-arena` build this is a process-local `Rc<Boxed>`
  heap allocation; the wrapped `AtomIndex` carries the canonical
  `erly_symbols::Atom` (an `Arc<str>`) inline. `Term::atom_indexed(idx)`
  (`term.rs:1527`) is the tabled variant; both are boxed.
- `Boxed::Atom(AtomIndex)` is a heap-payload variant (`tagged.rs:231`). Tag
  `0b011` -- which ADR 0013 section 1 RESERVED for a 40-bit immediate atom -- is
  unused; N3 step 4 kept atom/pid/port/ref boxed.
- `erly_symbols::Atom` is `Arc<str>` with **content-based** Eq/Ord/Hash
  (`erly/crates/erly-symbols/src/atom.rs:19`). `Atom::from_utf8("ok")` mints a
  FRESH `Arc<str>` every call -- there is no global intern, so the data pointer
  is NOT a stable identity; two "ok" atoms are equal by string, not by address.
- `dreamvm-atom-table::AtomTable` is a **per-runtime** sharded-RwLock instance,
  constructed ~30 places (every node, dist router, scheduler, CLI, test). Its
  `by_index(idx) -> Option<Arc<str>>` needs `&self` and does an ABA generation
  check. There is **no global singleton**.

**Why atoms stayed boxed (the load-bearing blocker, `tagged.rs:28-61`).**
`Term`'s `PartialEq`/`Ord`/`Hash`/`Display` are trait impls with **no
atom-table parameter**. An immediate atom carrying only a 40-bit index could not
recover its `Arc<str>` inside those impls, because (a) identity is string-based
and (b) there is no process-global index -> `Arc<str>` registry to consult. The
frozen golden oracle even carries two DISTINCT atoms both packed at
`index=0,gen=0`; an index-only immediate would collapse them to one word. So
making atoms immediate is gated on building a process-global atom registry --
"a separate, additive chunk" the ADR presupposes but DREAM never built.

This is the crux: **the immediate-atom question is not "invent an immediate
encoding" (the encoding, tag `0b011` + `AtomIndex::packed_low40()`, is already
specced). It is "build the process-global registry that lets the parameterless
trait impls resolve an atom index, and route ALL atom construction through it so
the index is canonical."**

## 2. Who creates boxed atoms (inventory)

- ~500 `Atom::from_utf8(...)` -> `Term::atom(...)` return sites across the BIF
  surface (lane K audit: bif-erlang 242, crypto 125, file 90, maps 36, ssl 33,
  inet 22). Most are cold (one-shot returns); a handful are storm-hot
  (`counters:add`/`atomics:add` return `ok` -- 1.2M/row).
- Loader atom literals -> tabled boxed atoms baked into the shared
  `Arc<DreamModule>` (atomic-boxed, shared across schedulers). These are the
  `ring` tuple tags (`next`/`token`/`done`), gen_server protocol tags, etc.
- ETF decode (`dreamvm-etf`) packs an `AtomIndex` and boxes it; the dist
  atom-cache resolves wire cache-refs to local boxed atoms per connection.
- `list_to_atom`/`binary_to_atom` mint dynamic atoms (table-insert then box).

## 3. HONESTY CORRECTION (gate #5): sieve and ring are NOT atom-bound

The brief's three attributions are "strong but indirect"; two do not survive
inspection:

- **sieve is a pure integer/cons workload.** Its hot loop is
  `[P | sieve([X || X <- Rest, X rem P =/= 0])]` (`sieve.erl:22`) -- immediate
  int heads, cons tails, ZERO atoms. `gc-region-retention-2026-07-10.md:216`
  attributes sieve's `Region::bump` 14-17% + `tagged::view` 10% +
  `Term::drop/clone` ~10% to "immediate-atoms territory (#40)". That is a
  **misattribution**: those are the cons/region path (allocation, cons word-copy
  clone, classify on cons/int). Immediate atoms would do **nothing** for sieve.
  Confirmed empirically below: step a moves sieve by 0.0%. Sieve's lever is the
  `reclaim_dead` boxed-head skip / `Region::len` O(1) leads (#41/#46), not
  atoms.
- **ring is bounded.** Its per-hop tuples (`{next,_}`/`{token,K}`/`{done,C}`)
  carry atom TAGS but immediate-int payloads. The tags are loader literals
  (already atomic-boxed, shared -- not re-minted per hop). Ring's per-hop cost
  is the cross-process `deep_copy` of the tuple, which re-boxes the tag atom on
  the receiver's heap. Immediate atoms WOULD shrink that copy (the tag becomes a
  bare word, no receiver-side box), but the win is bounded to one word per
  message, not a dominant term.

**The real atom rows are `counters`/`atomics` (the `ok` return storm) and
`gen_server`/`$gen_call` (protocol-tag + `{ok,Reply}` churn through the mailbox
copy).** The structural case for immediate atoms is those PLUS the
simplification payoff in section 5 -- not sieve/ring.

## 4. Step a (LANDED + measured): shared cached constant atoms

Cheap, zero-term-model-change win: cache the fully-built boxed `Term` for the
hot constant atoms in a process-wide `static`, hand out a `.clone()`. This
removes the per-return heap alloc + `Arc<str>` bump + dealloc, replacing them
with one atomic refcount bump/drop against an immortal cached box.

- New: `dreamvm-term/src/cached_atom.rs` -- `Term::cached_ok()` /
  `cached_error` / `cached_true` / `cached_false` / `cached_undefined` /
  `cached_badarg` / `cached_gen_call` / ... (16 names), each a
  `OnceLock<Term>` initialized under `with_shared_boxes` (ATOMIC `Arc` box).
  This is exactly the JIT `shim_store_bool` `TRUE_TERM`/`FALSE_TERM` pattern,
  generalized; a test pins `is_atomically_boxed()` (the arc-A UAF guard -- a
  process-local `Rc` box in a shared static double-frees across schedulers).
- Applied to the two measured-hot sites: `counters::ok()` and
  `erts_internal::ok()` (atomics), both of which had their own
  `OnceLock<Atom>` + per-call boxed-atom alloc (task #35). The cached atoms are
  UNTABLED, identical representation to the `Term::atom(...)` they replace, so
  every consumer (`==`/`Hash`/`Display`/match/store/send) is unaffected.

**Measured (boot-subtracted `instructions:u`, `--release`, default
`unsafe-arena`, DREAM `+S1`, REPEAT=5 counters / 3 controls):**

| row                 | baseline net | step-a net | delta        |
|---------------------|--------------|------------|--------------|
| counters_add +S1    | 4.954B       | 4.780B     | **-174M / -3.5%** |
| sieve_16000 (ctrl)  | 1.033B       | 1.033B     | 0.0% (as predicted) |
| ring_1000_50000     | 0.290B       | 0.290B     | 0.0% (uses no BIF `ok()`) |
| fib_30 (ctrl)       | 0.475B       | 0.475B     | 0.0% (no atoms) |

The controls are the honesty check: an atom change that moved sieve/fib would
mean the sieve attribution was right and my model wrong. None moved. Ring is
flat because its atoms are loader-literal tuple tags, not BIF `ok()` returns --
step a reaches only the return-storm sites (counters/atomics); ring's atom win
needs step b (the receiver-side tag copy). ~145 ins/return saved on counters is
exactly the boxed-atom alloc + dealloc + `Arc<str>` churn per `ok`.

Step a banks the **construction** side (alloc/dealloc/`Arc<str>` churn). It does
NOT touch the **clone/drop refcount traffic** or the `tagged::view` deref -- the
atom is still boxed. That residual is step b's territory.

## 5. Step b (DESIGNED, not implemented): true immediate atoms

Encode an atom as an immediate word (tag `0b011`, payload =
`AtomIndex::packed_low40() << 3 | TAG_ATOM`); DELETE `Boxed::Atom`. Then:
clone = word copy (no refcount), drop = no-op, `view` = tag check (no deref),
GC rootset shrinks (immediates are not traced), and the untabled-boxed-atom
arc-A UAF class DIES (there is no boxed atom to race; `with_shared_boxes`-for-
atoms becomes dead code).

### 5.1 The hard requirement: a process-global, monotonic atom registry

To resolve an index in the parameterless trait impls, a **process-global**
`index -> (Arc<str>, ord0)` table is required. Design it **monotonic /
immortal** (atoms never recycled) -- which is MORE OTP-faithful (OTP's atom
table is global and effectively never GC'd; atom GC is experimental, off by
default) and SIMPLER than today's per-runtime generational-recycling table:

- No generation/ABA -> frees the 16 generation bits (see 5.3).
- The OTP `+t` 1M cap becomes a global monotonic counter; exhaustion =
  `system_limit` on the offending process (already the resilience contract,
  `atom-table` `CapExceeded` doc).
- ADR 0004 clean: the registry maps index <-> the canonical
  `erly_symbols::Atom` (`Arc<str>`). It does NOT fork identity -- `Atom` remains
  the identity type; the registry is an index cache over it, the exact shape the
  per-runtime `AtomTable` already is. Multi-tenant (multiple atom namespaces per
  process) is v0.6-OUT (trust-model), so a single global instance is in scope;
  the per-runtime `AtomTable` becomes a thin façade over the global (or retires).
- Thread-safety: append-mostly. Reads (by_index for Ord-tie/Display) are hot;
  interns (one per unique atom) are rare. A sharded RwLock (today's shape) or a
  lock-free append-only structure (`boxcar`/`elsa`-style) both work; the
  lock-free read path is preferable under the multi-scheduler default.

### 5.2 Trait-impl adjudications

- **Eq -- index compare, NO lookup.** With a canonical global index (one index
  per unique string), index-equality <=> string-equality (OTP's `am_X == am_Y`).
  `Term::eq` for two atoms compares the payload bits. The golden-oracle
  index=0 collision is an artifact of manual `AtomIndex::pack(_, 0, _)`; under a
  real global interner "a" and "b" get distinct indices -> the oracle must be
  REGENERATED against real interning (it will then pass by construction).
- **Ord -- needs the string; ord0-in-word makes the common case lookup-free.**
  OTP orders atoms lexicographically (`erts_cmp_atoms`: ord0 then memcmp), NOT
  by index. Two options: (i) registry lookup (index -> ord0+name) in `cmp`; or
  (ii) **pack ord0 (first 4 bytes, 32 bits) into the immediate word** alongside a
  24-bit index (24 + 32 = 56 <= 61 available once generation is dropped, 5.3).
  Then `cmp` compares ord0 fields with no lookup for the common case (differing
  first 4 bytes) and falls back to a registry string compare only on an ord0
  tie -- OTP's exact ord0-then-memcmp, done in-word. **Recommend (ii).** (Eq is
  still just an index-bits compare, since same-atom => same index => same ord0 =>
  same word; ord0 in the word never breaks Eq.)
- **Hash -- by index, self-consistent (transition must be atomic).** `Term`'s
  internal `Hash` (imbl HamtMap keys, persistent_term, ETS) hashes the index;
  consistent iff ALL atoms are immediate (no mixed representation). The
  `phash2` BIF (portable string hash) is separate and HAS table access -- keep
  it string-based. Mixed representation is UNSOUND (boxed-vs-immediate hash
  disagreement) -> step b is **all-or-nothing**, no partial rollout.
- **Display -- registry lookup, cold.** Error/`~p` formatting; a lookup is fine.

### 5.3 System adjudications

- **GC: rootsets SHRINK.** Immediates are not traced; boxed-atom trace/reclaim
  work goes away. The arc-A untabled-boxed-atom hazard class dies entirely.
- **JIT type guards SIMPLIFY.** `dreamvm-types::classify` reads the index from
  the word (no deref) -> `Type::Atom{specific:Some(index)}`; the atom-immediate
  compare is a word compare; the `compiler.rs` atom cache-key becomes the index
  (canonical => different names always differ).
- **Distribution / ETF: unchanged wire format.** Wire encodes atom STRINGS (and
  per-connection atom-cache refs), resolved to LOCAL indices on decode. No
  cross-VM index sharing; the dist atom-cache is unaffected. (Confirmed: no wire
  change.)
- **`list_to_atom` limit semantics stay OTP-faithful.** Global monotonic
  counter vs the 1M cap; new-atom-at-cap = `system_limit` on the caller. Matches
  the current `AtomTable::CapExceeded` -> BIF `system_limit` contract, now
  process-global.

### 5.4 Blast radius + gate matrix (why it is its own lane)

Touches: dreamvm-term (word layout, delete `Boxed::Atom`, rewrite the atom
trait-impl arms, `AtomIndex` -> in-word), dreamvm-atom-table (global registry +
façade), ~500 construction sites (route through the global interner), the
loader (literals -> global index), ETF decode + dist atom-cache, dreamvm-types
classify, the JIT atom paths, GC roots, and the golden oracle (regenerate). Gate:
full differential oracle + BOTH modes (`safe-cons-box` and `unsafe-arena`) +
the ASan arc-A rigs (`trace_config_uaf.escript`) + Miri on dreamvm-term +
`cargo test --workspace`. This is a multi-commit, multi-week structural change
with real correctness surface. It should NOT be rushed inside a single lane.

### 5.5 Projected win

For counters: an immediate `ok` return is a bare word -- no alloc, no refcount,
drop is a no-op. The step-a residual (the atomic bump/drop I introduced + the
`view` deref) goes to zero, so step b recovers the rest of the boxed-`ok` cost
on top of step-a's -3.5%. For gen_server/`$gen_call`: every protocol tag and
`{ok,Reply}` atom in the mailbox `deep_copy` becomes a word copy (no
receiver-side box). Plus the non-perf payoff: `Boxed::Atom` deleted, the atom
arc-A UAF class eliminated, GC roots reduced.

## 6. Recommendation

1. **Ship step a** (landed, measured, zero regression, reusable helper). It is
   the safe, bankable construction win and it validates the model (sieve control
   flat).
2. **Pursue step b as its own staged lane**, using the design above
   (immortal-monotonic global registry + ord0-in-word + tag `0b011`, delete
   `Boxed::Atom`). It is the real structural win -- it removes the clone/drop
   refcount traffic and the `view` deref that step a cannot touch, kills the
   atom arc-A UAF class, and shrinks GC roots -- but its blast radius and gate
   matrix (5.4) make it unsafe to fold into this lane. The blocker is precisely
   the global registry the `tagged.rs` note names; this design builds it.
3. **Do NOT chase sieve/ring as atom wins** (section 3). Sieve is
   cons/region-bound (#41/#46); ring's atom win is bounded to one word per
   message copy.

## 7. erly follow-up spec

None required for step a. For step b, **no erly change is needed**:
`erly_symbols::Atom` (Arc<str>, content identity) stays the identity type; the
global registry is dreamvm-side infra (index cache over `Atom`), ADR-0004 clean.
If step b later wants ord0 computed once at intern and carried on `Atom` itself
(vs recomputed in dreamvm), that would be an erly-pool change -- but the current
`AtomTable::ord0_of` already computes it dreamvm-side, so it is optional.

## 8. Validation (step a)

- `dreamvm-term` `cached_atom` unit tests (5): equals-fresh, distinct-names,
  idempotent, `is_atomically_boxed` (arc-A guard), Display -- pass under BOTH
  `unsafe-arena` (the real atomic-box path) and `safe-cons-box`.
- `dreamvm-term` full suite 2832 tests pass incl. `golden_vectors` (the frozen
  atom oracle -- my change did not perturb it); `dreamvm-atom-table` +
  `dreamvm-bif-erlang` in the same run.
- `dreamvm-interp` counter/atomic/oracle/atom slice: 45 pass.
- `cargo test --workspace --no-run`: all test targets compile (no consumer
  break).
- `just gate` clean on dreamvm-term + dreamvm-bif-erlang (fmt + clippy
  `-D warnings` + `cargo xtask check-layers` ok).
- counters/atomics correctness byte-identical (`{4,300000,1200000}`).
- **ASan matrix (nightly `-Zsanitizer=address`, `unsafe-arena` default, the
  arc-A surface I touched by adding cross-scheduler-shared atom statics):**
  - `trace_config_uaf.escript` -- all 5 static-store sites survived, 0 aborts.
  - `subsys_counters +S4` -- 4 workers on 4 schedulers concurrently
    clone/drop the cached `ok`; correct answer, 0 aborts (the DIRECT
    cross-scheduler test of the cached atomic box).
  - `mscheduler_stress +S8` (64 procs x 20000 boxed-term handoffs) -- clean.
  This is the same discipline the JIT `store_bool_caches_thread_shareable_terms`
  guard uses (unit assertion + ASan end-to-end): the cached atoms are atomic and
  immortal, so they are categorically outside the raw-process-heap-box UAF class
  the rig guards, and the run confirms it.
