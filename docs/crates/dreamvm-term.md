# dreamvm-term

Status: ready
Milestone: v0.4 (Repr::Resource + Repr::BigInt + ErasedResource + ResourceRef; P1+P2; Repr::Fun A1c; Display G2-prep); v0.5 (Repr::MatchContext + BinaryMatchContext for binary pattern matching, A1; BinaryBuilder for binary construction, A2)
Layer: 4 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The foundational data model for DREAM. Owns the `Term(u64)`
tagged-word newtype that every other DREAM crate uses as the currency of
values, plus the in-VM identity wrappers (`AtomIndex`, `Pid`, `Ref`,
`Port`, `BifRef`) that appear inside `Repr` variants.

Sits at the bottom of the DREAM stack with no DREAM-crate
dependencies. It consumes `erly-symbols` for canonical identity
types, plus `num-bigint` / `num-traits` (the `BigInt` variant) and
`imbl` (the large-map HAMT). Per ADR 0004, the identity types are
wrapped here for in-VM packing but never forked; the canonical
identity remains in erly.

## Scope

- **`pub struct Term(u64)`** -- a tagged 64-bit machine word (narrow-Term
  chunk N3, ADR 0013; **LANDED**). The universal currency type across the
  BEAM-facing surface (BIFs, interpreter, mailbox, distribution).
  `size_of::<Term>() == 8` (OTP's word-faithful `Eterm` width), locked by a
  `const` static assertion in `term.rs`.

  **The tagged-word layout** (low 3 bits = primary tag, see `tagged.rs`):
  `0b010` small int (sign-extended `i61` immediate -- the measured fib lever),
  `0b001` cons (a `*const ConsCell`), `0b110` special (nil = 6, non_value = 14
  via a `[5:3]` subtag), `0b000` boxed (a `*const Boxed` to a heap payload).
  Every other value -- bignum, float, atom, ref, fun, port, resource, pid,
  tuple, flat/HAMT map, binary, bitstring, match-context -- is a `0b000`-boxed
  payload (`Boxed { tag, payload }`); the payload types are byte-identical to
  the N0 enum's. The tagged-word storage flip is the C1 perf lever: an
  immediate small int clones as a word copy with no drop glue, and the
  per-process term store (X-register file, young-heap floor, mailbox/pdict/
  literal slots) shrinks ~4x (32 -> 8 bytes per slot).

  **The unsafe kernel (`tagged.rs`).** The tag/untag/deref/alloc/dealloc
  primitives (Strict/Exposed Provenance: `map_addr` / `expose_provenance` /
  `with_exposed_provenance_mut`, no int-to-ptr casts) live behind safe
  wrappers (`classify` / `view` / `view_mut` / `into_owned` / `drop_word` /
  `clone_word`). `clone_word`/`drop_word` keep a flat `match w & TAG_MASK`:
  the immediate arm is the `_ =>` fallback. C13 (`docs/design/
  c4-copying-collector.md` 9.11.16) investigated splitting the immediate case
  into an `#[inline(always)]` fast path delegating to a `#[cold]` heavy helper
  (the prescribed lever for the C4-flip fib regression) and measured it at
  **0% on fib** -- LLVM already outlines the boxed/cons Drop/Clone glue, so the
  split is a non-win and was reverted (the C4 fib regression is a
  `Dispatcher::run` layout effect, not a `clone_word`/`drop_word` inlining
  effect). `dreamvm-term` relaxes `#![forbid(unsafe_code)]` to
  `#![deny]` + the single `#[allow(unsafe_code)] mod tagged;` (ADR 0013
  section 4). Miri (`cargo +nightly miri test -p dreamvm-term`) gates the
  provenance/UB soundness; the frozen golden-vector oracle
  (`tests/golden/term_golden.txt`) gates the BEAM-observable projections.

  **The `Repr`-shaped match surface** survives as the `ReprView` /
  `ReprViewMut` / `ReprOwned` projections (`repr_view.rs`) produced by
  `view()` / `view_mut()` / `into_repr_owned()`; the storage flip bounded its
  own blast radius to `term.rs` / `tagged.rs` because no consumer matches on
  storage. `Drop` (boxed free + iterative cons-spine walk via the
  `mem::forget` ownership dance) and `Clone` (immediate word-copy; boxed
  deep-clone; iterative cons rebuild) delegate to the kernel.

  **The cons-cell slab pool (`cons_pool.rs`, C4 -- the sieve lever).** A
  SECOND audited `#[allow(unsafe_code)]` module, now the **DEFAULT cons
  path** (ADR 0009 perf gate); the safe `Box` path is the `safe-cons-box`
  opt-out feature. It swaps the per-cons `Box::new`/`Box::from_raw`
  round-trip in `tagged::cons_alloc`/`cons_take` for a thread-local slab pool
  with an intrusive free-list: one global-allocator call per 4096-cell slab
  instead of one per cell. The RAII contract is byte-identical (a cell frees
  exactly when its owning `Term` drops; the head/tail drop on the same
  iterative spine walk); only WHERE the 16 bytes go changes. Ownership is
  decided by the cell ADDRESS against the local pool's slab ranges (no lock,
  no syscall, the entire single-process single-thread sieve case); a genuine
  cross-thread drop routes through a process-global slab registry to the
  owner's `Mutex`-guarded remote-free stack (`#[cold]`). Measured **54.8%
  faster (2.21x) on sieve N=2000**, clearing the ADR-0009 >=20% gate.

  **Sound across cross-thread teardown (the fix that unblocked default-on).**
  Slab storage is `Arc`-owned and live-cell-counted: the backing array is
  co-held by the owning `Pool` and the registry, and freed only when the slab
  is fully drained AFTER its pool is gone -- so a cons cell reachable from a
  cross-thread-owned structure (a `ProcessTable` torn down on a different
  thread than the `spawn_scoped` worker that allocated the cells) keeps its
  slab alive until that cell is itself freed. An earlier first-slice model
  tied slab storage to THREAD lifetime and aborted `cargo test --workspace`
  in `dreamvm --test dets_probe` with a teardown UAF; the Arc-owned model
  fixes it. The live count is split to keep the HOT PATH atomic-free (a
  per-cons atomic erased ~40% of the win): a plain pool-local `usize` while
  the pool is alive, published once to a shared atomic at `Pool::drop`,
  touched only by the cold cross-thread teardown path. Gated on the full
  `cargo test --workspace` differential (the `dets_probe` UAF, now in the
  default preflight path) + Miri on the `cons_pool` kernel incl. the
  `allocating_thread_dies_first_then_freed_elsewhere` teardown regression
  test (same permissive-provenance posture as `tagged.rs`; no new provenance
  hazard). See ADR 0009's C4 entry + `docs/design/c4-cons-arena.md` section 9.
  The full OTP copying collector (arena owns cons memory, RAII off,
  reachability trace) is the deferred follow-on. See
  `docs/design/c4-cons-arena.md`.

  **The C4 copying-collector S2 primitives (`arena_kernel.rs`).** A THIRD
  audited `#[allow(unsafe_code)]` module, behind the `unsafe-arena` feature
  (**DEFAULT-ON as of C15 -- the v0.6 GC-spine perf milestone**; the top-level
  `dreamvm` / `dreamvm-cli` carry `default = ["unsafe-arena"]`, this crate keeps
  `default = []` and is enabled transitively, so a flip-OFF reference build is a
  `--no-default-features` away for the ADR-0008 oracle). The HamtMap interior is
  ALWAYS off-heap `Box`-RAII (the C1.6 promotion: `hamt_from_sorted_pairs` /
  `hamt_off_heap` in `term.rs`, wired through every `Term::map_from_*` /
  `hamt_map` constructor and every map-mutation BIF/opcode), so the
  `visit_boxed_interior_slots` HamtMap arm's no-op evacuation is sound and its
  C1.5 tripwire holds non-vacuously under the live arena. (The default-ON gate
  C14 attributed to a HamtMap interior leak was, per C15/ASan, actually a
  scheduler arena-lifetime bug -- the SE-3 post-GC `current_arena` re-install
  dangling across process exit -- fixed in `dreamvm-sched`, not here; the C1.6
  promotion was already complete + sound.) It owns the
  raw-cons primitives the Cheney copying kernel in `dreamvm-gc` is built on,
  co-located here because they operate on the cons *representation* and reuse
  `tagged.rs`'s provenance idiom: `ConsPtr` (a provenance-carrying `*mut
  ConsCell` wrapper -- `head_word`/`tail_word`/`set_head_word`/`set_tail_word`,
  `is_forwarded`/`forwarded_to`/`mark_forwarded` for the `TAG_MOVED` = `0b111`
  forwarding mark in the from-space `head` word + the fwd pointer in `tail`, and
  `retag_word` = `expose_provenance() | TAG_CONS`), the region-private bump
  `Slab` (NO free-list / NO cross-thread `Arc` -- a collector `Region` is
  process-local and discarded wholesale, so the `cons_pool` teardown machinery
  is unnecessary), and the word<->`Term` boundary (`classify_word`/`slot_word`/
  `rewrite_slot`/`into_word`/`from_word`) so the `dreamvm-gc` collector never
  touches `Term`'s private raw word or writes `unsafe` against the rep. The
  provenance discipline is `tagged.rs`'s exactly: NEVER bit-copy a tagged cons
  `u64` across a relocation -- copy the cell, synthesise the to-space word from
  the fresh pointer's exposed provenance. Gate: `cargo +nightly miri test -p
  dreamvm-term --features unsafe-arena arena_kernel` GREEN. Wired live to the GC
  and DEFAULT-ON (C2 + C15). See `docs/design/c4-copying-collector.md` (S2 +
  9.11.18) and ADR 0009.

  **Caller invariant: every word the kernel classifies is a VALID `Term`
  encoding.** `classify_word` / `visit_boxed_interior_slots` / the
  `boxed_ref`/`boxed_mut` helpers REQUIRE a live, well-formed term word from
  their callers: a `0b000` (boxed) word's pointer bits MUST be a non-null,
  8-aligned live `Rc<Boxed>` / `Arc<Boxed>` (per-box kind, arc A) / `Box<Boxed>`
  (flip OFF) address, and a `0b001` (cons) word MUST address a live cell. The kernel never produces a malformed word
  and treats its appearance as a caller invariant violation, not a case to
  handle.

  **GAP-9 RESOLVED (slot-1, 2026-06-14) -- the kernel was the MESSENGER,
  not the cause.** The `dialyzer --build_plt --apps erts` UB abort presented
  as a malformed word reaching `head_word` / `boxed_mut` during the arena GC
  trace (a `0x0` boxed word, or a cons into a freed slab). Two earlier
  hypotheses were both refuted: it is NOT an interp/`dreamvm-bif-erlang`
  boxed-`Arc<Boxed::Fun>` over-release, and NOT a collector forwarding miss.
  The actual cause is a **rootset-completeness bug in `dreamvm-sched`** (the
  C12 X-register narrowing dropped live `x_regs[12..16]` from the GC
  rootset; their young cells were bulk-reclaimed and a later GC re-encountered
  the dangling register). The arena kernel's `Arc` accounting and forwarding
  primitives were always sound (evac raw-copies a boxed head word but the
  from-space cell is forwarding-marked, so the reference cleanly MOVES to
  to-space); the kernel simply dereferenced the dangling word the missing
  root left behind. No masking guard was added to the hot deref path (it
  would mask the upstream rootset bug and regress the dispatch-sensitive hot
  loop); the fix is conservative full-X-rooting in the scheduler. See
  `docs/crates/dreamvm-gc.md` Open question 0 and `docs/process/backlog.md`
  GAP-9 for the full diagnosis + the cheap `debug_dangle_tripwire` that
  pinned it.

  **`Term::copy_into` immediate fast path (Gate-2 messaging lever).**
  `copy_into` is the cross-boundary deep copy a message send pays into the
  receiver's arena (OTP's `copy_object_x` -> `copy_struct`,
  `erts/emulator/beam/copy.c`). It is now front-gated by an immediate check --
  `tagged::is_heap_word` -- that mirrors OTP's `is_immed(obj)` short-circuit
  (`copy.c:54`): an immediate term (small int / nil / non_value -- and, in
  DREAM's boxed-identity layout, anything that is not a boxed/cons heap word)
  returns a bare-word copy with NO `CurrentArena` scope setup and NO deep walk.
  This skips the thread-local read+replace + RAII restore on every immediate
  message (gen_server reply tokens, counters, the ring token) -- the criterion
  `term_copy` bench (`benches/term_copy.rs`, run `--features unsafe-arena`)
  measures the immediate copy at **~2.3 ns -> ~1.0 ns, ~52-56%** off, with the
  heap shapes (tuple / cons-list / binary) unchanged. The bare-word result is
  independent by construction (an immediate has no heap payload to share), so it
  is byte-identical to the full path under BOTH flip states; cross-crate proof is
  `dreamvm-process` / `dreamvm-sched` (the live message send/receive path) green
  flip-ON and flip-OFF. The cons-spine copy itself remains the iterative
  collect-then-fold (OTP's single forward pass); a recursive forward-order build
  was measured and REVERTED -- it won on tiny shapes but regressed real lists
  ~2-4x (per-frame cost dominates the tight loop), a clear no-win.

  **`copy_into` binary share (Gate-2 messaging lever; arc B, 2026-07-02).** A
  whole-byte binary is `Boxed::Binary(Arc<[u8]>)` (arc B: the bytes carry their
  OWN atomic refcount, decoupled from the outer box -- the `BitBinary` sibling
  already did this). C BEAM does NOT byte-copy a large binary on send: a binary
  over the on-heap limit (`ERL_ONHEAP_BINARY_LIMIT` = 64) is an off-heap,
  refcounted `BinRef` that `copy_struct` shares via a refcount bump (`copy.c:836`).
  DREAM mirrors this on the INNER `Arc<[u8]>`: `deep_copy_word` makes a FRESH outer
  box for a binary of ANY size but SHARES the inner `Arc<[u8]>` (an `Arc` bump, O(1),
  no byte copy) -- `deep_copy_boxed`'s `Boxed::Binary(bytes.clone())`. It no longer
  aliases the outer `Arc<Boxed>` word (the pre-arc-B `boxed_clone_word` large-binary
  shortcut was removed -- the "bridge"), and `ONHEAP_BINARY_LIMIT` was retired from
  the copy path (the size boundary no longer gates the share: all sizes share the
  inner bytes). This decoupling is the arc-A precondition -- the cross-thread share
  now lives entirely on the inner atomic `Arc<[u8]>`, so the outer box is free to be
  non-atomic `Rc` (see the arc-A note below). Sound under the same argument that lets
  `HamtMap` / `BitBinary` / `Resource` share their off-heap interiors in
  `deep_copy_boxed`: a `Boxed::Binary` carries NO interior `Term` into either
  process's collectable Region, and the `Arc<[u8]>` is a heap-
  independent allocation that outlives both processes' GCs, freed only at
  strong-count zero. Binaries are immutable -- `ReprViewMut::Binary` (now
  `&mut Arc<[u8]>` under arc B) is constructed in `view_mut` but never matched by
  any consumer, and a writable binary in OTP is pinned/copied before mutation
  (`erts_pin_writable_binary`), so a shared reference is observationally identical
  to a deep copy. Refcount correctness is proved by the flip-ON-gated
  `deep_copy_binary_shares_inner_bytes_in_a_fresh_outer_box` test (fresh outer box +
  shared inner `Arc<[u8]>` + drop-safety across sizes 8/64/65/4096) and the four
  multi-scheduler ASan stress rigs. `bs_start_match` also SHARES the subject's
  `Arc<[u8]>` (`Term::as_binary_arc`) -- zero-copy match-start, was a full subject
  copy per match start. Cross-crate proof: `dreamvm-process` / `dreamvm-sched` (the
  live message send/receive path) green flip-ON and flip-OFF.

  **arc-A per-box refcount kind (2026-07-02).** The outer boxed payload is no longer
  unconditionally `Arc<Boxed>` under the flip: a per-box bit-48 tag
  (`BOXED_ATOMIC_FLAG`) selects NON-ATOMIC `Rc<Boxed>` for process-local boxes (the
  common case -- a single scheduler thread owns them, so no atomic RMW on the
  clone/drop hot path) and ATOMIC `Arc<Boxed>` for SHARED-cross-thread boxes (module
  literals baked into the shared `Arc<DreamModule>`, and the off-heap form --
  ETS/persistent_term/detach). Chosen at alloc via a thread-local (`with_shared_boxes`
  / `OffHeapScope` set it), recovered at clone/drop from the word bit so
  `clone_word`/`boxed_drop`/`boxed_take`/`boxed_strong_count` dispatch atomic-vs-not
  (the collector is unchanged -- it routes through those). `boxed_ptr` masks bit 48.
  ASan-validated (a blanket `Arc->Rc` heap-corrupted on a shared module literal; the
  per-box split is the fix). See `docs/perf/experiments/arc-a-refcount.md`. Maps were measured and
  left unchanged: a large `HamtMap` already shares its off-heap interiors
  (`imbl::HashMap` structural share, ~30 ns flat), and a small `Map` (sorted Vec)
  is an OTP on-heap map that is correctly copied per-pair -- no waste to remove.

  **The word-ownership invariant (boxed `Arc` refcount discipline, flip-ON).**
  Under `unsafe-arena` every LIVE boxed `Term` word (tag `0b000`) owns exactly
  ONE `Arc<Boxed>` strong reference. The two operations that must keep this
  balanced (`tagged.rs`):
  - **Duplicating a boxed word into another slot** (a register, a cons head, a
    tuple element, a message, a spawn arg) goes through `clone_word`, whose
    `TAG_BOXED` arm is `boxed_clone_word` = `Arc::increment_strong_count`. One
    new live slot, one new strong ref.
  - **Dropping a boxed word slot** goes through `drop_word` -> `boxed_drop` =
    one `Arc` decrement; the payload (and its inner `Resource` / `BitBinary`
    `Arc`, SE-12) frees only at strong-count zero.

  The hazard the invariant guards is the **cons-`Clone`-is-a-word-copy** seam
  (section 9.3.3): cloning a cons word is a verbatim copy that does NOT recurse
  into the spine or bump a boxed interior's `Arc`. That is correct INTRA-process
  -- both word-copies alias one arena cell the GC owns and reclaims collectively.
  It is WRONG across a process / off-heap boundary: a boxed interior reached
  through an aliased cons would then be shared by two independent owners under a
  single `Arc` count, and the first to drop frees it under the other (a
  use-after-free the GC trace later trips on via
  `arena_kernel::visit_boxed_interior_slots` -> `boxed_mut`). So any path that
  hands a term to a NEW owner that will independently drop it must DEEP-COPY
  (`Term::copy_into`, which `deep_copy_word`s each boxed interior into its own
  allocation), never `clone`. The spawn-arg install (`ProcessImpl::set_args`,
  `dreamvm-interp`) is one such boundary -- it `copy_into`s, not `clone`s, the
  child's entry arguments (OTP's `copy_struct` into the new process); the
  flip-ON-gated regression
  `tagged::tests::copy_into_independently_counts_a_fun_inside_a_list_gap9`
  pins the contrast (clone aliases a fun-in-a-list without bumping it;
  `copy_into` makes an independent count that survives the source's drop). Under
  flip-OFF `copy_into` is behaviourally `clone`, so the shipped default build is
  byte-identical.

  **Atom / pid / port are boxed, NOT immediate (a documented deviation from
  ADR 0013 section 1's immediate-atom / immediate-pid/port design).** The
  reason is load-bearing: DREAM atom identity is string-based (`AtomIndex`
  delegates `Eq`/`Ord`/`Hash` to the canonical `erly_symbols::Atom`, an
  `Arc<str>`, per ADR 0004), pid/port identity needs the canonical node
  `Atom` + `creation`, and `Term`'s `Eq`/`Ord`/`Hash`/`Display` are
  **table-free trait impls** -- DREAM has no process-global index ->
  `Arc<str>` registry, and the per-node `NodeIndexTable` is unreachable from
  those impls (the playbook's own section 5.4 wrinkle). The frozen oracle
  proves the constraint: two distinct atoms packed at the same `index=0`
  would collapse to one immediate word. So every identity type carrying a
  node `Arc<str>` (atom, pid, port, ref) stays a boxed payload for N3; the
  headline levers (immediate small int, `size_of` 8) land regardless. Making
  atom/pid/port immediate is a future additive chunk (it needs the global
  atom registry the ADR presupposes) -- the projection makes it invisible to
  consumers, so it lands later with zero downstream churn.

  **i61 boundary (ADR 0013).** The immediate small range is `i61`
  (`[-2^60, 2^60-1]`); an `i64` outside it boxes as a `BigInt` (a
  value-identical integer term). This is *wider* than OTP's `i60`, so any
  integer OTP keeps small DREAM also keeps small -- no BEAM-observable
  divergence (Display / `cmp` / `eq` / ETF identical; OTP itself bignums
  `i64::MAX`). The golden oracle's three boundary entries
  (`int_i64_max` / `int_i64_min` / `bigint_just_past_i61`) had their internal
  `Debug` label and fixed-seed `hash` regenerated for the new canonical-`BigInt`
  form; no `display`/`ord`/`eq` line changed.

  The per-variant disposition under the N3 tagged word (the projection
  arm names are the `ReprView` / `ReprOwned` arms; the storage column is
  the tagged-word encoding, not an enum variant):

  - `Int(i64)` (small integers) -- **immediate** (`0b010`, sign-extended
    `i61`). The fib lever.
  - `Nil` -- **immediate** (`0b110`, subtag 0 -- word = 6).
  - `NonValue` -- **immediate** (`0b110`, subtag 1 -- word = 14); see below.
  - `Cons(head, tail)` -- **cons** (`0b001`, a `*const ConsCell`).
  - `Atom(AtomIndex)` -- **boxed** (`Boxed::Atom`). NOT immediate: atom
    identity is the canonical `Arc<str>` (ADR 0004), unrecoverable from a
    table-free trait impl; see the boxed-atom deviation note above.
  - `BigInt(num_bigint::BigInt)` -- **boxed** (`Boxed::BigInt`).
    Arithmetic BIFs promote `Int` to `BigInt` on overflow and demote back
    to `Int` when the result fits the `i61` immediate range, matching OTP's
    normalize-to-small behaviour. OTP source: `erl_arith.c` `IS_SSMALL`
    check. The demote invariant keeps a `BigInt` always out of `i61` range,
    so each integer value has exactly one canonical representation
    (`Eq`/`Ord`/`Hash` soundness).
  - `Float(f64)` -- **boxed** (`Boxed::Float`); DREAM is integer-bound, so
    boxing the float dodges NaN-boxing at no cost on the named workloads.
  - `Pid(Pid)`, `Port(Port)`, `Ref(Ref)` -- **boxed** (`Boxed::Pid` /
    `Boxed::Port` / `Boxed::Ref`). ADR 0013 reserved `0b100`/`0b101` for
    immediate local pid/port via the N2 `node_index` packed-word, but N3
    kept them boxed (the boxed-atom deviation note above applies: the
    canonical node `Atom` + `creation` is unrecoverable from a table-free
    `Eq`/`Ord`/`Hash`/`Display`). `Ref` was always boxed (160-bit ids, as
    OTP boxes refs). The N2 `NodeIndexTable` pack/unpack helpers remain for
    the dense-channel-number / `pid_to_list` fix (they key on the packed
    word independently of the `Term`'s storage). The table-free `Display`
    prints the OTP channel number `0` for a **local** pid/port/ref (the
    `nonode@nohost` sentinel), matching OTP's `ref_channel_no` /
    `pid_channel_no` / `port_channel_no` -> `ERST_INTERNAL_CHANNEL_NO` (==0,
    NOT the creation; `erl_node_container_utils.h:114`); a non-zero creation
    on a local term still prints channel `0`. The dense node-index for a
    *remote* term needs the per-node table and is the authoritative
    `ref_to_list/1` / `pid_to_list/1` / `port_to_list/1` BIFs' job; the
    table-free `Display` falls back to the raw creation for a non-sentinel
    node (best-effort debug, never claimed byte-faithful for remote terms).
  - `Resource(ResourceRef)` -- **boxed** (`Boxed::Resource`); opaque
    resource handle (v0.4 P1). Identity-compared; not ETF-serialisable.
    Ranks with references (rank 2) in the term ordering, matching OTP's
    magic-reference implementation of NIF resources.
  - `Tuple(Vec<Term>)` -- **boxed** (`Boxed::Tuple`).
  - `Map(SortedMap)` / `HamtMap(imbl::HashMap<Term, Term>)` -- **boxed**
    (`Boxed::Map` / `Boxed::HamtMap`); small/large map representations.
  - `Binary(Arc<[u8]>)` -- **boxed** (`Boxed::Binary`); the byte-aligned binary
    fast path. `Arc<[u8]>` backing (arc B, 2026-07-02) -- shared, not byte-copied,
    on cross-process send.
  - `BitBinary(BitBinary)` -- **boxed** (`Boxed::BitBinary`); a bit-granular bitstring: a `bit_len`-bit
    view at `bit_offset` over shared `Arc<[u8]>` backing bytes (OTP's
    `ErlSubBits` + `BinRef` fused; `erl_bits.h:60`/`:135`). Ranks with
    `Binary` (rank 10) and compares against it by bits then bit length
    (`utils.c` `compare_terms` BITSTRING case). **Canonical-repr
    invariant:** a byte-aligned, whole-byte value is *always* `Binary`,
    never `BitBinary` -- the `Term::bitstring(data, bit_offset, bit_len)`
    constructor eagerly demotes byte-aligned views to the `Binary` fast
    path, exactly as `Term::bigint` demotes an in-range bignum to `Int`.
    This keeps `Eq`/`Ord`/`Hash` sound and every byte-aligned consumer
    byte-for-byte unchanged. Added in bit-binary chunk 1
    (`docs/design/bit-level-binary-representation.md`); the match /
    construct sites that *produce* sub-byte values land in chunks 2-3, so
    as of chunk 1 no sub-byte `BitBinary` flows through the term layer.
  - `NonValue` -- internal sentinel; not a BEAM term. Used by
    `#[bif]`-generated wrappers to signal that the BIF raised an
    exception (via `process.set_exception`) and the caller must
    propagate it. Must never appear in a mailbox, a live register
    that escapes the BIF-dispatch boundary, or ETF-encoded output.
  - `MatchContext(BinaryMatchContext)` -- **boxed** (`Boxed::MatchContext`); internal binary
    pattern-match cursor (v0.5 A1); not a user-visible BEAM term.
    Threaded through the `bs_start_match*` / `bs_match` / `bs_get_tail`
    opcode sequence and discarded when matching completes. Like
    `NonValue`, it must never appear in a mailbox, an escaping register,
    or ETF-encoded output -- it mirrors OTP's `ErlSubBits` match context
    (flagged `ERL_SUB_BITS_FLAGS_MATCH_CONTEXT`), which is opaque to
    Erlang. `term_rank`/`Ord`/`Hash` treat it as a sentinel (panic on
    rank/ordering; deterministic discriminant-only hash).
- **`Term::NON_VALUE: Term`** -- associated constant; the canonical
  sentinel value (`Term(tagged::NON_VALUE_WORD)`, word = 14). The dispatch loop checks
  `Term::is_non_value()` after every BIF wrapper call.
- **`Term::is_non_value() -> bool`** -- returns `true` iff the term
  is the `NonValue` sentinel.
- **`Term::atom(Atom) -> Term`** -- construct an atom term outside
  the live atom table (index=0, generation=0). See doc for foot-gun
  caveat. Intended use: `#[bif]` macro's OnceLock-cached `rust_panic`
  atom.
- **`AtomIndex`** -- the packed in-VM atom identity. Wraps
  `erly_symbols::AtomId`; carries the 24-bit index + 16-bit
  generation that the atom table assigns at intern time. Packed
  layout: 24-bit index + 16-bit generation + 24-bit reserved. Under N3
  an atom is a `Boxed::Atom(AtomIndex)` payload; `v0.1` does not manually
  pack a tag into `AtomIndex`.
- **`Pid`, `Ref`, `Port`** -- `#[repr(transparent)]` in-VM wrappers over
  the `erly_symbols` canonical types. They appear inside `Boxed` payloads,
  so they carry DREAM's in-VM packing while delegating identity semantics
  to `erly-symbols` (ADR 0004).
- **`NodeName`** -- a bare `pub use erly_symbols::NodeName` re-export, not a
  wrapper. Unlike `Pid`/`Ref`/`Port` it is never a `Repr` variant (it does
  not appear inside `Term`), so there is no in-VM packing to add; wrapping
  it would be an empty newtype. The canonical type is used directly.
- **`NodeIndexTable` + the pid/port packed-word conversions (`node_index`
  module; narrow-Term chunk N2, ADR 0013 section 2).** The SAFE substrate the
  tagged-`u64` flip (N3) builds on -- added on top of the still-boxed
  `Repr` enum, validated in isolation, no `unsafe`. It owns:
  - **`NodeIndexTable`** -- the dense node-name `Atom` <-> `u32` index +
    current `creation` map. Index `LOCAL_NODE_INDEX` (0) is pinned to the
    local node (OTP's `ERST_INTERNAL_CHANNEL_NO`); remote nodes get dense
    indices from 1, mirroring how the atom table assigns atom indices
    (ADR 0004's "wrap-with-in-VM-packing" pattern applied to the node
    atom). The table is the authority for **creation-recovery**: a live
    node has one current creation per index, so the packed word stores
    `{ node_index, serial, id }` (pid) / `{ node_index, id }` (port) and
    `creation` is recovered on unpack -- the lossy-reverse direction,
    exactly like recovering an atom's `Arc<str>`. API: `new`,
    `local_node`/`local_creation`/`set_local_creation`, `index_of`
    (intern), `lookup_index`, `node_of` (OTP's
    `erts_channel_no_to_dist_entry`), `creation_of`, `pack_pid`/`unpack_pid`,
    `pack_port`/`unpack_port`, `ref_key`.
  - **`PackedWord`** -- the 61-bit immediate payload (high 3 bits always
    zero, so N3's primary-tag bit-or has no overlap). `bits()` / `from_bits()`.
  - **Field-level pack/unpack** (`pack_pid_fields`/`unpack_pid_fields`,
    `pack_port_fields`/`unpack_port_fields`) -- pure, table-independent.
    Layout (ADR 0013 section 1): pid `node_index:24 | serial:16 | id:21`; port
    `node_index:24 | id:37`. A pid/port whose id/serial overflows the field
    width returns `None` ("must box") -- the `000`-boxed `Pid`/`Port`
    fallback at N3, exactly as OTP boxes oversized/external pids. Identity
    is never lost; the immediate is a fast path for the common case.
  - **`channel_no`** -- the `pid_to_list`/`port_to_list`/`ref_to_list` `N`
    slot: 0 for the local node, else the dense node index (OTP's
    `dist_entry_channel_no` = `atom_val(sysname)`). This is the canonical
    home for the dense channel number, retiring the "Dense channel-number
    index space" backlog item: the in-VM node index *is* the node atom's
    dense index, OTP's exact model. (The `dreamvm-bif-erlang`
    `ref_node_slot` BIF helper already emits this OTP-faithful shape --
    local 0, remote atom index -- verified against live OTP 29.0.1
    (`<0.10.0>` self, `<10766.7.2>` remote, `#Port<10766.1234>`,
    `#Ref<10766.30.20.10>`); rewiring it to thread a `NodeIndexTable`
    through `ProcessTable` is N3's flip, when the packed word becomes the
    in-VM representation.)
  - **`RefKey`** -- the creation-free `(node_index, ids)` lookup key the
    timer/monitor/alias tables key on (the OTP posture: id-words alone,
    creation table-derived). This is the canonical destination the three
    `normalize_*_for_lookup` shims (in `dreamvm-bif-erlang` /
    `dreamvm-timer` / `dreamvm-distribution`) collapse onto. **The shim
    *removal* is deferred to N3** (per ADR 0013 section 2.5, "do as much as is
    safe + isolated"): until the tagged-`u64` flip makes the packed word
    the in-VM representation, the `erly_symbols::Ref` value still carries
    a creation those shims strip, so removing them now would ripple across
    three crates without simplifying anything. N2 lands the building block;
    N3 dissolves the shims onto it.
- **`next_ref_counter()` / `ref_counter_words()`** -- the single
  node-wide unique-reference source. Every ref minted anywhere in a
  DREAM node draws from one `AtomicU64`: `make_ref/0`
  (`dreamvm-bif-erlang`), process monitor / `spawn_monitor`
  (`dreamvm-bif-erlang::fresh_ref`), and timer refs (`dreamvm-timer`).
  This crate is the common downward dependency of all three callers
  (the layer DAG allows it -- `bif-erlang` and `timer` both depend on
  `term`), so it is the natural home for the shared counter. `nonode@nohost`
  refs share node and creation 0, so their identity reduces to the id-word
  triple alone; when each space ran its own counter starting at 1 they
  minted byte-identical refs early in a node's life. That is silent
  corruption on the `gen_server` path -- a `make_ref/0` call tag and a
  monitor ref flow through the same mailbox and are matched against each
  other in `receive`, so a colliding pair mis-routes a `{'DOWN', Ref, ...}`
  as a call reply. One counter dissolves the hazard. `ref_counter_words`
  splits the `u64` into the `(lo, hi)` id words OTP's `NEWER_REFERENCE_EXT`
  wire format expects; the split is injective across the `u32::MAX`
  boundary, so distinct counters always map to distinct refs.
- **`BifRef`** -- the BIF reference type used in IR operands.
  `pub struct BifRef(u32)` -- index into the BIF registry built
  at VM startup (a static array at v0.1; the `inventory`-driven
  shape lands with the `#[bif]` macro at v0.2 per ADR 0003).
  Stable within a `dreamvm` instance; re-resolved on restart.
- **Conversion helpers** between `Term`, the `ReprView` / `ReprOwned`
  projections, and the underlying identity types. Zero-cost where the
  layouts permit (`#[repr(transparent)]` newtypes; `Term::from(AtomIndex)`
  constructs a `Boxed::Atom(...)` payload).
- **`PartialEq` / `Eq` / `PartialOrd` / `Ord` / `Hash` impls** on
  `Term`. `Eq` matches BEAM's `=:=` (exact equality: same type AND same
  value; `Int` never equals `Float`). `Ord` is BEAM's total term ordering
  (number < atom < ref < fun < port < pid < tuple < map < nil < list <
  binary; resources rank with refs), extended with a deterministic
  tie-break (`Int < Float` on numeric equality; bit-pattern comparison for
  `±0.0`) to satisfy Rust's `Ord` contract. `Hash` is consistent with `=:=`.
  Atom-vs-atom ordering is lexicographic on the UTF-8 atom name (via
  `AtomIndex::Ord` -> `erly_symbols::Atom`), matching OTP's `erts_cmp_atoms`
  used by `<`/`>` and `compare/2`; the atom-table-index order OTP uses for
  *flatmap key layout* is a separate path (`otp_map_key_cmp`). See the Open
  questions section for the full OTP citation.
- **Named constructors** (v0.5 A1 widened the public surface):
  `Term::int(i64)`, `Term::binary(Vec<u8>)`, `Term::match_context(..)`,
  plus accessors `Term::as_binary() -> Option<&[u8]>`,
  `Term::as_match_context()`, and `Term::as_match_context_mut()`. These
  back binary pattern matching (`Term::binary` materialises extracted
  sub-binaries; `Term::int` builds extracted integers).
- **Type-test predicates (single source of truth, task #60):** a full set of
  `Term::is_*` helpers that mirror the `erlang:is_*/1` BIF semantics exactly.
  Added at the task-60 type-test-dedup pass. Both the `erlang:is_*/1` BIF bodies
  (`dreamvm-bif-erlang/src/type_tests.rs`) and the ETS match-spec `eval_guard`
  (`dreamvm-ets/src/match_spec.rs`) delegate to these helpers. A new `Repr`
  variant requires updating the helpers only, not both sites.

  Full set: `is_integer()` (Int|BigInt), `is_number()` (Int|BigInt|Float),
  `is_float()`, `is_atom()`, `is_binary()`, `is_list()` (Nil|Cons),
  `is_tuple()`, `is_map()`, `is_pid()`, `is_reference()`, `is_port()`,
  `is_function()`. Plus the pre-existing `is_bigint()` (internal), `is_fun()`
  (alias for `is_function()`), `is_resource()` (internal/DREAM-additive),
  `is_non_value()` (sentinel check).

  `Term::bigint()` enforces the normalise-to-`Int` invariant unconditionally:
  it runs `n.to_i64()` and returns `Repr::Int` when the value fits, so a
  `Repr::BigInt` can never hold an i64-range value regardless of build mode.
  Without that invariant a non-normalised `BigInt(5)` would cmp-equal but not
  eq-equal to `Int(5)`, silently breaking the `Ord` contract and all three
  comparison paths (`=:=`, `==`, ETS guards).

### Constructor / accessor API + the "no naked `Repr` outside term.rs" invariant (narrow-Term chunk N1, ADR 0013)

N1 is the constructor-wrapping pre-pass that isolates the N3 representation
flip (the tagged 64-bit `Term`) to `term.rs` alone. The whole workspace
constructs and inspects `Term` through a complete named API; no crate other
than `dreamvm-term` names a `Repr::` variant for *construction*. When N3
rewrites these bodies, every call site is already routed and stays untouched.

**Constructors** (each wraps the still-boxed `Repr`; N3 rewrites the bodies):

- `Term::int(i64)`, `Term::float(f64)`, `Term::bigint(NumBigInt)`
  (demotes to `Int` when in `i64` range), `Term::bigint_or_int(..)` (alias).
- `Term::atom(Atom)` (untabled, packs `index=0, gen=UNTABLED_GEN`),
  `Term::atom_indexed(AtomIndex)` (table-resolved index).
- `Term::nil()`, `Term::cons(head, tail)`, `Term::tuple(Vec<Term>)`.
- `Term::pid(Pid)`, `Term::port(Port)`, `Term::reference(Ref)`.
- `Term::binary(Vec<u8>)`, `Term::bitstring(Arc<[u8]>, bit_offset, bit_len)`
  (demotes byte-aligned views to `Binary`).
- `Term::map_from_pairs(..)`, `Term::map_from_sorted_unchecked(..)`
  (the only map constructors; `Repr::Map` / `Repr::HamtMap` have no naked
  public constructor by design -- the small/large split is an internal
  invariant).
- `Term::fun(FunClosure)`, `Term::resource(ResourceRef)`,
  `Term::match_context(BinaryMatchContext)`.
- `Term::NON_VALUE` (const sentinel).

**Accessors** (borrow the inner payload; `None` for the wrong shape):

- `as_int() -> Option<i64>`, `as_float() -> Option<f64>`,
  `as_bigint() -> Option<&NumBigInt>`, `as_atom() -> Option<&AtomIndex>`.
- `as_cons() -> Option<(&Term, &Term)>`, `as_tuple() -> Option<&[Term]>`.
- `as_pid() -> Option<&Pid>`, `as_port() -> Option<&Port>`,
  `as_reference() -> Option<&Ref>`, `as_resource() -> Option<&ResourceRef>`,
  `as_fun() -> Option<&FunClosure>`.
- `as_binary() -> Option<&[u8]>`, `as_bit_binary() -> Option<&BitBinary>`,
  `as_match_context()` / `as_match_context_mut()`.
- `is_nil()` plus the full `is_*` predicate set above.

**The N1 invariant:** outside `dreamvm-term`, no crate constructs a `Term` by
naming a `Repr::` variant. The single check is

```
rg "Repr::" crates/ -g '!crates/dreamvm-term/**'
```

returned, after N1, only term *inspection* sites that pattern-match `Repr::`
variants directly (`match &t.0 { Repr::Tuple(..) => .. }`, `if let`, `matches!`,
`let Repr::.. = ..`). N1 deliberately left these multi-arm / binding matches:
a mechanical accessor rewrite of a multi-arm match would change control flow and
risk a semantic regression, violating N1's green-by-construction contract.
**N3 step 3 has since migrated all of them onto the `ReprView` projection**
(see the step-3 section below); after step 3 the `rg` check returns only
non-code residue, and no crate outside `dreamvm-term` names the enum in code.

### `ReprView` projection API + golden-vector oracle (narrow-Term chunk N3 steps 1-2, ADR 0013)

N3 steps 1-2 land the two preparatory pieces that de-risk the eventual
tagged-`u64` storage flip (step 4), both confined to `dreamvm-term` and
green-by-construction on the still-boxed N0 enum. Step 3 (migrating the
workspace's ~7800 `match &t.0 { Repr::X => }` inspection sites onto
`view()`) and step 4 (the `Term(u64)` flip + `tagged.rs` unsafe kernel) are
separate, later chunks. See `docs/design/narrow-term-n3-playbook.md`.

**Step 2 -- the `ReprView` projection.** The N3 strategic call (playbook
section 5) is *projection, not rewrite*: `Term` will store a `u64`, but the
`Repr`-shaped match surface stays, served on demand through a borrowed view.
This crate now exposes that view as three sibling enums plus their accessors:

- `Term::view(&self) -> ReprView<'_>` -- the hot borrowed read projection.
  Each arm mirrors a `Repr` variant; heap arms borrow the payload
  (`Tuple(&[Term])`, `Cons(&Term, &Term)`, `Binary(&[u8])`, ...), immediates
  carry the decoded value. The ~7800 inspection sites migrate via the
  mechanical rename `&t.0` -> `t.view()`, `Repr::` -> `ReprView::`, keeping
  the match-arm structure and the compiler's exhaustiveness check.
- `Term::view_mut(&mut self) -> ReprViewMut<'_>` -- the mutable projection
  for the rare in-place mutation sites (`match &mut t.0 { Repr::Tuple(v) =>
  v.push(..) }`); heap arms borrow `&mut`.
- `Term::into_repr_owned(self) -> ReprOwned` -- the by-value owned
  projection, the projection-model sibling of `into_repr()`, for consumers
  that want to *own* the payload without cloning.

TODAY each is a thin shim over the boxed N0 enum (`view()` matches `&self.0`
and borrows); step 4 re-implements the three bodies over the tagged word with
no call-site change. The flip's blast radius is therefore bounded to
`term.rs`/`tagged.rs` exactly as ADR 0013 promised, and rollback of step 4 is
a single `git revert` invisible to every downstream crate.

*The pid/port wrinkle.* ADR 0013 section 5.4 flags pid/port as the one arm
that, at step 4, cannot be borrowed: the tagged word holds only the packed
`{node_index, ...}`, so the canonical `Pid`/`Port` is recovered by value
through the `NodeIndexTable`. While N0 still stores a boxed `Pid`/`Port`,
`view()` borrows it (`ReprView::Pid(&Pid)`), preserving the by-reference shape
every other arm has and the exact shape step 3 renames onto. No site needs the
table to *match* on `ReprView::Pid`; only the sites that materialize a
canonical `Pid` (`pid_to_list`, ETF, `~p`) reach the table, and those carry a
runtime context. The table-free `as_pid()` / `as_port()` accessors stay as the
"I only need to know it is a pid" migration target; step 4 adds the
table-taking recovery accessor alongside them.

*`AtomIndex::packed_low40()`.* The playbook flagged this accessor as
unverified. It was missing and is now added: it returns the low 40 bits of the
packed representation (24-bit index + 16-bit generation, reserved high bits
masked off) -- the exact payload the step-4 atom immediate carries in
`Term`'s bits `[63:3]` (`(packed_low40() << 3) | TAG_ATOM`). Because the
reserved field is zero in v0.1 it equals `as_packed()` today; the mask is
explicit so it stays correct if the reserved field is ever claimed. The
`from_packed_low40()` reconstructor is *not* added here: rebuilding a full
`AtomIndex` requires recovering the canonical `Atom` through the atom table
(the ADR 0004 lossy-reverse path), which is foundation-tier runtime state this
crate does not hold; that reconstruction is a step-4 concern.

**Step 1 -- the frozen golden-vector oracle.** A curated corpus of `Term`
values (every `Repr` arm; the `i61` small-int boundary; bignums in/out of
`i64`; float `-0.0`/`NaN`/subnormal/`inf`; tabled/untabled/quoted atoms;
1..3-id-word refs incl. the trailing-zero case; local+remote pid/port; empty,
flat-32 and HAMT-33 maps; nil, proper/improper/string/long-spine lists;
binaries, a sub-byte bitstring, and the byte-aligned-demotes-to-`Binary`
invariant; one resource; `non_value`) is serialized to a committed,
human-reviewable fixture at `crates/dreamvm-term/tests/golden/term_golden.txt`
by `tests/golden_vectors.rs`. The frozen projections are the ones this crate
owns: `Debug`, `Display` (`~p`), a fixed-seed reproducible `Hash` (FNV-1a 64,
since the std `DefaultHasher` seed is not a stability contract), and the
pairwise `Ord` and `Eq` matrices over the orderable subset. The replay test
runs against the current N0 build (passing by construction, proving the corpus
+ serialization are correct); step 4 re-runs the identical replay post-flip,
and any divergence is a hard failure naming the entry + projection. The
fixture is regenerated only deliberately, by a human, after an intentional
semantic change: `DREAM_REGEN_GOLDEN=1 cargo test -p dreamvm-term --test
golden_vectors`, then review the diff.

*Frozen-projection scope.* ETF wire bytes (`term_to_binary`) appear in the
playbook's corpus but are deliberately absent here: ETF lives in `dreamvm-etf`,
which *depends on* `dreamvm-term`, so a foundation-tier test cannot reach the
encoder without inverting the layer DAG. The ETF projection is covered by the
ADR-0008 differential `.beam` gate (step 4's merge bar) and may grow a sibling
golden fixture on the `dreamvm-etf` side. `non_value`/`match_context` are
excluded from the `Ord`/`Eq` matrices (`term_rank` panics on them; their
`Debug`/`Display`/`Hash` are still frozen), and the corpus carries exactly one
resource because resource `Hash`/ordering are `Arc`-pointer-based and
run-nondeterministic -- its hash line records a sentinel, its single-entry
ordering rows are deterministic.

### `Repr`-match -> `ReprView` migration (narrow-Term chunk N3 step 3, ADR 0013)

Step 3 is the mechanical sweep that moved every workspace `Repr::`-pattern
*inspection* site off the boxed enum and onto the `view()` / `view_mut()` /
`into_repr_owned()` projections (playbook section 5, Option A). After it:

- `match &t.0 { Repr::X(..) => }` -> `match t.view() { ReprView::X(..) => }`
- `if let Repr::X(..) = &t.0` -> `if let ReprView::X(..) = t.view()`
- `matches!(t.0, Repr::X(..))` -> `matches!(t.view(), ReprView::X(..))`
- `&mut t.0` in-place mutation -> `t.view_mut()` / `ReprViewMut::X`
- by-value `into_repr()` consumers -> `into_repr_owned()` / `ReprOwned::X`
- residual naked construction (`Term(Repr::Nil)` etc.) -> the `Term::*`
  constructors; the by-value catch-all reconstruction added
  `Term::from_repr_owned(ReprOwned) -> Term`, the inverse of
  `into_repr_owned()` (used where a consumer destructured a term, handled some
  arms, and needs to rebuild the original for the fall-through path).

Three projection-shape consequences the rename surfaces, all green-by-construction:

- `ReprView::Int`/`ReprOwned::Int` carry an *owned* `i64`, not `&i64` as the
  old `Repr::Int` arm did. Sites that wrote `*n` drop the deref; sites passing
  `n` where `&i64` was expected (`(0..=N).contains(&n)`) add the borrow.
- `ReprView::Cons` is a *two-field* `(&Term, &Term)` arm; the old single-binding
  `Repr::Cons(cell)` + `cell.0`/`cell.1` becomes `Cons(head, tail)`.
- the boxed arms (`Pid`, `Ref`, `Resource`, `BigInt`, `MatchContext`, ...) yield
  one borrow level, not two: `(*p).clone()` / `b.to_vec()` replace the old
  `(**p).clone()` / `b.clone()` on the `&Box<_>` payload.

The `#[bif]` macro's `cost = "len(argN)"` DSL lowering (`dreamvm-bif-macro`
`cost.rs`) also emits the projection now -- a fully-qualified
`::dreamvm_term::ReprView::Cons(_, __cell_t)` list walk -- so every BIF declared
with a `len(argN)` cost charges proportionally to its argument length without
naming the enum.

**The invariant after step 3:** no crate outside `dreamvm-term` references the
`Repr` enum in *code*. The check

```
rg "Repr::" crates/ -g '!crates/dreamvm-term/**'
```

returns only non-code residue -- doc comments, `panic!`/`assert!` message
string literals (`"expected Repr::Atom"`), `.erl`/`.toml` fixture data, and
`dreamvm-ir`'s unrelated `ModuleRepr` type (substring match). The single
remaining `Repr`-import-suppression stub in a test (`_use_repr(_r: Repr)`,
a residue of an earlier partial pass) was deleted. This is exactly ADR 0013's
"isolate the flip to `term.rs`" promise delivered: **step 4 (the `Term(u64)`
storage flip + `tagged.rs` unsafe kernel) now touches only `term.rs` /
`tagged.rs` in `dreamvm-term`** -- it re-implements the three projection bodies
over the tagged word with zero downstream call-site change. The remaining
`Repr::` references inside `dreamvm-term` itself (the still-boxed N0 enum, its
constructors, and the projection shims) are step 4's fix list.

### Binary match context (v0.5 A1)

- **`pub struct BinaryMatchContext`** (module `match_context`) -- a position
  cursor over shared base bytes: `Arc<[u8]>` base + current bit offset +
  total bit length. Built by `bs_start_match*`, advanced through a
  `bs_match` command sequence, and discarded at match end. The base is
  shared via `Arc<[u8]>` so the context and any sub-binaries it spawns alias
  the original storage without copying, and without `unsafe`. Mirrors OTP's
  `ErlSubBits` (`erl_bits.c:81`). Methods: `from_bytes`, `from_bitstring`
  (seed a context from a sub-byte `BitBinary` -- the re-match path),
  `bits_remaining`, `bit_pos`/`bit_len`/`set_bit_pos`, `get_integer`,
  `get_binary`, `get_tail`, `skip`, `match_eq`. `get_binary`/`get_tail`
  return a `Repr::BitBinary` view for a sub-byte result and a `Repr::Binary`
  for a byte-aligned one, via the `Term::bitstring` demotion (bit-binary
  chunk 2).
- **`pub struct FieldFlags`** -- decoded `BSF_*` field flags
  (`little`/`signed`/`native`), per `erl_bits.h:461-465`. `native` resolves
  to the host byte order at extraction time.
- **`pub enum BitExtractError`** -- `NotEnoughBits` (maps to a match
  failure / branch, per OTP's `THE_NON_VALUE` return), `InvalidUtf8`, and
  `InvalidFloatSize`. The former `Unaligned` variant was removed in
  bit-binary chunk 2: a non-byte-aligned binary/tail result is now a
  representable `Repr::BitBinary`, not an error.

  Integer extraction is bit-exact against `erts_bs_get_integer_2`
  (`erl_bits.c:170`): MSB-first bit order, big-endian byte assembly,
  little-endian byte reversal, two's-complement sign extension, and
  promotion to `Repr::BigInt` for results outside `i64`. Fields `<=64`
  bits read through a `u64` register; the per-bit BigInt reader remains
  the reference and the path for wider integer fields. The same u64 reader
  backs float bit extraction, `match_eq` for `<=64`-bit literals, and
  `match_bytes` chunk compares.

### Binary builder (v0.5 A2)

- **`pub struct BinaryBuilder`** (module `binary_builder`) -- the
  construct/produce side: a growable bit buffer that `bs_create_bin`
  segments push into MSB-first. Methods: `new`, `from_prefix` (the
  `<<Acc/binary, ...>>` append case), `from_bitstring` (the
  `<<Acc/bitstring, ...>>` append over a sub-byte accumulator),
  `push_integer`, `push_binary`, `push_utf8`/`push_utf16`/`push_utf32`,
  `push_float`, `push_string`, `bit_len`, and `finish`. Mirrors OTP's
  `erl_bits.c` put primitives (`erts_bs_put_integer:1019`,
  `erts_bs_put_binary:1271`, `erts_bs_put_utf8:1330`,
  `erts_bs_put_utf16:1378`, `erts_bs_put_float`).
- **`pub struct BuildFlags`** -- construction endianness
  (`little`/`native`). `signed` is intentionally absent: it does not
  affect the two's-complement bit layout and the compiler drops it from
  `bs_create_bin` segments (`beam_ssa_codegen.erl` `bs_args`).
- **`pub enum BuildError`** -- `Badarg` (bad segment value type, negative
  size, bad UTF codepoint, or a sub-byte source in a `/binary` (unit 8)
  segment) and `SystemLimit` (size exceeds the binary cap). The former
  `Unaligned` variant was removed in bit-binary chunk 3: a non-byte-
  aligned *result* is now a representable `Repr::BitBinary`, not an error.

  The builder accumulates *bit-granularly* (sub-byte fields pack across
  byte boundaries, so a WS-frame header `<<Fin:1, Op:4, Mask:1, Len:7>>`
  builds correctly). `finish` hands the bits to `Term::bitstring`, which
  demotes a byte-aligned result to the `Repr::Binary` fast path and keeps
  a sub-byte result (e.g. `<<1:1>>`) as a `Repr::BitBinary`. `push_binary`
  accepts both a `Repr::Binary` and a sub-byte `Repr::BitBinary` source
  (the latter for bitstring concatenation, `<<A/bitstring, B/bitstring>>`),
  reading from the source's bit offset; the `all`-case `unit` alignment
  check mirrors `erts_bs_put_binary_all` (`size % unit != 0` -> badarg).
  Integer construction is bit-exact against `erts_bs_put_integer`
  (`erl_bits.c:1019`): MSB-first layout, big/little byte order,
  two's-complement truncation to the field width.

### `NativeRecord` -- OTP 29 typed records (v0.7)

- **`pub struct NativeRecord { module, name, is_exported, fields:
  Vec<(AtomIndex, Term)> }`** and the `Boxed::NativeRecord(Box<NativeRecord>)`
  arm (boxed like `Fun`/`MagicRef` -- a cold, larger, rare payload). A native
  record instance is a distinct boxed term (NOT a tuple), self-describing: it
  carries the defining module + name + export flag + the field values paired
  with their field-name atoms, in definition order. Constructor
  `Term::native_record`, accessors `Term::as_native_record` /
  `Term::is_native_record`.
- **GC:** each field VALUE is a GC-traced interior `Term` slot
  (`visit_boxed_interior_slots` / `deep_copy_boxed` / `clone_boxed`); the field
  atoms are immediates. Term equality/order/hash are structural over
  `(module, name, is_exported, fields)`; records rank between tuples and maps
  (OTP `_DEF` tags). `~p` prints `#Module:Name{k = v,...}` in field order.
- Consumed by the native-record opcode arms in `dreamvm-interp` and the
  `erlang:is_record/1,2,3` BIFs. ETF (`RECORD_EXT`) encoding is deferred (honest
  `UnsupportedTermShape`); see `docs/crates/dreamvm-interp.md`.

## Out of scope

### Out of domain

- **Atom interning and table management.** That is
  `dreamvm-atom-table`. `dreamvm-term` owns the `AtomIndex` shape;
  the table that allocates indices lives one layer up. The split
  resolves the would-be circular dep (`Boxed::Atom(AtomIndex)` in
  `dreamvm-term` would otherwise need to depend on `dreamvm-atom-
  table`).
- **Exception machinery.** Three-class taxonomy (error / exit /
  throw), try / catch unwinding, stack trace generation -- all
  `dreamvm-error`. `dreamvm-term` owns the `Term` value; the
  surrounding control flow is elsewhere.
- **BIF dispatch table population.** The `BifRef` type lives here;
  the registry that resolves a `BifRef` to a callable lives at
  `dreamvm-bif-erlang` (and at v0.2+, in any `dreamvm-bif-X`
  crate that uses the `#[bif]` macro).
- **NaN-boxed / per-context representations.** v0.4+ JIT may use
  alternative representations at call sites; the BEAM-facing
  surface remains `Term`. Future work, not v0.1 work.
- **ETF encode / decode.** That lives at `erly-etf`. `dreamvm-
  term` types may have `From<erly_etf::Term>` and reverse impls
  (a v0.2 ETF I/O follow-on), but the encoder / decoder is not
  here.

### Deferred (with engineering reason)

- **f16 (half-precision float) construction: single-rounding round-to-nearest-
  even (FIXED in H1; was a Z3 truncation bug, then a rejected double-rounding
  port).** `binary_builder::f64_to_f16_bits` now does a SINGLE f64->f16 rounding,
  matching the path pinned OTP 29.0.1 uses on x86-64: `FP16_FROM_FP64(x)` =
  `(_Float16) x` (`erts/emulator/beam/erl_bits.c` lines 45-53, 1404-1411). The
  software fallback `f32_to_f16((float) x)` only runs when `_Float16` is
  unavailable; its f64->f32->f16 *double*-rounding diverges from the hardware
  path on values whose two roundings disagree (e.g. f64 `12.238281437831244`:
  single `0x4a1f`, double `0x4a1e`), on subnormals (`3.05e-05`: `0x0200` vs
  fallback `0x0001`), and on overflow (`100000.0`: `0x7c00` inf vs fallback NaN
  `0x7e1a`). Rust's `f16` primitive is still nightly-only (1.92), so this is a
  hand-rolled one-hop RNE: keep the top 10 mantissa bits, round on the FULL
  dropped f64 tail (guard + sticky), ties-to-even; saturate to +/-inf at f16
  exponent 31 (incl. rounding carry); correct subnormal handling; underflow to
  signed zero. Differentially verified against LIVE OTP 29.0.1 over 2000 random
  f64 values plus a boundary set (the unit test `f16_bits_matches_live_otp_
  hardware_path`). Pinned by the `dreamvm-interp` `interp_oracle.toml`
  float16(0..4) tie entries (the `known_divergence` marker removed) PLUS three
  `float16_edge` entries (subnormal / overflow / double-rounding) whose expected
  bytes come from live OTP and which fail against the old f32-hop code.
- **Standalone differential oracle for term ordering.** Not built, and not
  planned as a separate generator. *Engineering reason:* BEAM term ordering
  across mixed types (number vs atom vs ref vs pid vs tuple etc.) is already
  exercised against the pinned OTP transitively, through real `.beam`
  execution in the dreamvm-interp and dreamvm-bif-erlang C2 oracles. A
  standalone term-ordering oracle would re-verify the same behaviour through
  a narrower path; the cross-type ordering it would check is covered by the
  bytecode oracles plus the algebraic property suite here. (There is no
  `cargo xtask gen-term-oracle` command and no `tests/fixtures/` directory
  in this crate.)

- **Bigint variant.** `Repr::BigInt(num_bigint::BigInt)` landed at v0.4 P2
  alongside arith BIF promotion. No allocator required: num_bigint manages
  its own heap allocation via `Vec<u32>` internally. The prior engineering
  reason (needs v0.2 allocator) was resolved by choosing a pure-Rust bignum
  library rather than coupling to the GC heap. Closed.
- **Map representation: CLOSED (v0.6 Chain T).**
  `Repr::Map(SortedMap)` is the small-map representation (<=32 entries);
  `Repr::HamtMap(im::HashMap<Term, Term>)` is the large-map representation
  (>32 entries, `MAP_SMALL_MAP_LIMIT` = 32). Both are enforced at the type
  level: `SortedMap` is a newtype with private inner field; construction is
  only via `SortedMap::new` (sorts + deduplicates) or `SortedMap::from_sorted`
  (asserts in debug builds). `compare_maps_sorted` implements OTP-faithful
  map comparison: size first, then non-atom key-value pairs in BEAM term
  order, then atom key-value pairs in atom-table-index order (matching OTP's
  `compare_flatmap_atom_keys`). `SortedMap` stores atom keys in lexicographic
  string order for binary-search lookup; the comparison re-sorts the atom
  partition by `AtomIndex::index()` without changing storage.
  `maps:to_list/1`, `maps:keys/1`, `maps:values/1` return entries in sorted
  key order (string order for atoms) for both representations. Two `.beam`
  fixtures (OTP 29.0.1) validate: `map_large_iteration` (100-entry HAMT,
  iteration order), `map_compare` (equality across construction paths); both
  are `#[ignore]`d pending resolution of the pre-existing duplicate-BIF-
  registration defect in `BifTable::new()` (introduced by the port-BIF-
  wiring commit). OTP source: `erts/emulator/beam/utils.c`
  `compare_flatmap_atom_keys` (~line 1536); comment at line 1999: "All keys
  are sorted in term order except atoms which are sorted by atom index."

- **Bit-level binaries (bitstrings / non-byte-aligned values).** A
  genuine sub-byte bitstring value is now represented as
  `Repr::BitBinary` (`bit_binary` module), a bit-offset/bit-length view
  over shared `Arc<[u8]>` backing bytes (the bit-binary chunks; see
  `docs/design/bit-level-binary-representation.md`). The canonical-repr
  invariant keeps a byte-aligned, whole-byte value as `Repr::Binary`:
  `Term::bitstring` demotes any byte-aligned view back to the fast path.
  Both the match side (`BinaryMatchContext::slice_bits`, chunk 2) and the
  construct side (`BinaryBuilder::finish`, chunk 3) return the canonical
  repr -- a sub-byte `binary`/`get_tail`/`bs_create_bin` result is a real
  `BitBinary`, no longer an `Unaligned` error. The remaining bit-binary
  work is the type-test/size BIFs over a `BitBinary` (`is_binary`,
  `bit_size`, `byte_size`; chunk 4) and the `Repr::Binary`-consumer audit
  (ETF, ETS keys, `binary_to_list`; chunk 5) -- tracked in the design doc.

## Definition of done

The crate is `Status: ready`. The shipped surface as of v0.5:

- `Term`, `Repr`, `AtomIndex`, `Pid`, `Ref`, `Port`, `BifRef`,
  `NodeName` types defined and public.
- `Repr` covers the full BEAM term universe plus DREAM-internal
  sentinels: `Atom`, `Int(i64)`, `BigInt`, `Float(f64)`, `Pid`, `Ref`,
  `Port`, `Resource`, `Cons`, `Nil`, `Tuple`, `Map(SortedMap)` /
  `HamtMap` (small/large maps), `Binary` (byte-granular), `Fun`
  (local + external), `NonValue` (BIF-exception sentinel), and
  `MatchContext` (binary-match cursor).
- Conversion helpers (`From` / `Into` impls) between `Term` and
  identity types, between `Term` and primitive Rust types where
  unambiguous.
- BEAM term ordering on `PartialEq` / `Eq` / `PartialOrd` / `Ord`, plus
  a `Hash` consistent with `=:=`. Verified differentially via the C2
  dreamvm-interp and dreamvm-bif-erlang `.beam` oracles plus the
  algebraic property suite (`tests/term_ordering_property.rs`).
- Binary match (`BinaryMatchContext`) and construct (`BinaryBuilder`)
  surfaces with bit-exact integer/float/UTF handling against OTP's
  `erl_bits.c`; `format_float` matching OTP's Ryu `to_chars` layout;
  `format_float_scientific` for OTP-faithful C `printf("%.*e")` output
  (the shared implementation behind `erlang:float_to_list/1,2`'s scientific
  path and `lists:concat/1`'s float element path).
- Constructed-input conversion round-trips and the property suite cover
  the term surface. ETF round-trip real-fixture tests via `erly-etf`
  remain a v0.6-IN follow-on (no conversion consumer yet; see Open
  questions).
- Scope doc at `Status: ready` per ADR 0005.

## Performance budget

There is no measured per-operation budget yet: this crate has no
`benches/` directory and no committed Criterion artifact. The hot-path
operations and their *expected* (not measured) cost shape:

- **Term construction**: expected zero-cost. `Term::from(Int(42))` is a
  `mov` plus a discriminant set; no allocation.
- **Term comparison** (same-tag, same-rank): expected single-digit ns --
  integer / float / atom comparisons are direct.
- **Term comparison** (cross-tag): expected a small constant branch cost
  for the type-rank lookup on top of the same-rank cost.
- **AtomIndex equality**: expected ~the cost of a `u64` compare;
  `#[repr(transparent)]` over `erly_symbols::AtomId`.

These are projections from the `#[repr(transparent)]` layout and the
discriminant-match cost, NOT benchmark numbers. Cold-path workloads
(BigInt construction, Tuple cloning) are "don't be embarrassing." A
Criterion harness with real numbers is a v0.6 performance-parity item;
until it lands the stance here is "don't be embarrassing," not a budget
to certify against.

## Test strategy

- **Unit tests**: large in-module suites in `term.rs`, `atom_index.rs`,
  `binary_builder.rs`, and `match_context.rs` cover ordering arms,
  `=:=`/`==` semantics, the Hash/Eq contract, fun local-vs-external
  rules, map comparison, and bit-exact binary match/construct paths.
  The float / f16 golden values are pinned against the mise-pinned OTP
  (`float_fmt.rs`, `binary_builder.rs`). `float_fmt.rs` also covers
  `format_float_scientific` with OTP-verified golden tables at three
  precision levels (decimals 0, 4, 20), including exponent-padding
  boundary cases.
- **Property tests**: `tests/term_ordering_property.rs` checks the
  algebraic order invariants (reflexivity, antisymmetry, transitivity,
  totality) over generated terms, plus deep-cons-chain regression tests
  that the iterative Hash/Eq/Ord/Drop impls do not overflow the stack.
  `tests/map_sort_invariant.rs` and `tests/match_context_property.rs`
  cover the map sort invariant and binary extraction.
- **Differential tests against C BEAM**: BEAM term ordering across mixed
  types is exercised transitively through the C2 dreamvm-interp and
  dreamvm-bif-erlang `.beam` oracles, which run real bytecode against the
  pinned OTP. There is no standalone term-ordering oracle generator.
- **ETF round-trip real-fixture tests**: a v0.6-IN follow-on, triggered
  when a `Term <-> erly_etf::Term` conversion consumer exists.

## Runtime stance

Sans-io. Pure data + algorithms. No `tokio`, `async-std`,
`socket2`, `mio` dependencies; no async functions. Per ADR 0002,
foundation tier.

## Dependencies

- `erly-symbols` (workspace dep). Identity types.
- `num-bigint` (workspace dep). Bigint variant (v0.4 P2).
- `num-traits` (workspace dep). `ToPrimitive` for BigInt-to-f64 in mixed comparisons.
- `imbl` (workspace dep). Persistent HAMT backing `Repr::HamtMap` (large maps, >32 entries).

No DREAM-crate dependencies; this is the foundation.

## v0.4 P1 architecture: ErasedResource + ResourceRef relocation

`ErasedResource` and `ResourceRef` moved from `dreamvm-resources` (layer 5) to
`dreamvm-term` (layer 4) at v0.4 P1. The move enables `Repr::Resource(ResourceRef)`
to exist at layer 4 without creating an upward dependency (dreamvm-term depending on
layer-5 dreamvm-resources). Key decisions:

- `ErasedResource` is now `pub` (was `pub(crate)`) so `dreamvm-resources` can
  implement it on its `ResourceInner<T>` from outside this crate.
- `ResourceRef::from_erased` is `pub` (was `pub(crate)`) so
  `Resource<T>::as_resource_ref()` can call it from dreamvm-resources.
- `dreamvm-resources` re-exports both types for backwards-compat.
- `type_mismatch_error` was removed from `ResourceRef` (it returns `ResourceError`
  which lives in dreamvm-resources, creating a circular dep). BIF-facing crates
  construct `ResourceError::TypeMismatch` directly; a convenience helper will land
  in a BIF-facing crate at B2.

## v0.4 P2 architecture: Repr::BigInt + arith promotion

`Repr::BigInt(num_bigint::BigInt)` added at v0.4 P2. Key decisions:

- BigInt sorts at number rank (rank 0) alongside `Int` and `Float`. Cross-variant
  `Ord` comparisons promote `Int` to `BigInt` (lossless) or convert BigInt to `f64`
  (lossy, same as OTP) for Float comparisons.
- `=:=` (Term::Eq): `BigInt(10) =/= Int(10)` -- different representations.
  `==` (beam_eq in dreamvm-bif-erlang): `BigInt(10) == Int(10)` -- numeric coerce.
  OTP source: `utils.c` `eq` function (BIG_SMALL path).
- Hash uses discriminant 12u8 + `num_bigint::BigInt`'s own Hash impl, ensuring
  equal BigInts (same value) hash equal. Distinct from Int's discriminant 0u8.
- `Term::bigint_or_int(n)` demotes to `Int` when `n.to_i64()` succeeds, matching
  OTP's normalize-to-small behaviour (erl_arith.c `IS_SSMALL` check).
- No `num-bigint` lifetime coupling to DREAM's GC heap: num_bigint owns its storage
  via `Vec<u32>`. GC tracing visits `BigInt` variants but does not recurse into them
  (no embedded `Term` children).

## Open questions

- **Atom ordering in `Term::cmp`. CLOSED (not a real divergence).**
  A backlog entry claimed DREAM uses string order while OTP uses atom-table-index
  order for `<`/`>` and `compare/2`. Research against OTP source disproves this:
  `erts_cmp_atoms` (`erl_utils.h:193`) compares atoms by `ord0` (first 4 bytes of
  the name packed as a big-endian integer) then byte-by-byte -- lexicographic on
  UTF-8 bytes. OTP's general `compare_terms` (`utils.c:1737`) calls `erts_cmp_atoms`
  for atom-vs-atom. DREAM's `AtomIndex::Ord` delegates to `erly_symbols::Atom::Ord`
  (also lexicographic via `Arc<str>`): the orderings are identical.
  `compare_flatmap_atom_keys` (`utils.c:1536`) uses atom-table-index order, but that
  is an internal flatmap key layout concern -- not visible through `<`/`>` or
  `compare/2`. DREAM already handles both paths correctly: `Term::cmp` uses string
  order (via `AtomIndex::Ord`); `otp_map_key_cmp` uses index order for flatmap key
  comparison (via `AtomIndex::index()`). Tests in `atom_index.rs` and `term.rs`
  lock in both semantics. OTP source: `erl_utils.h:193`, `utils.c:1737`, `utils.c:1536`.

- **Ref `creation` dropped from `compare_refs` / `=:=`. RESOLVED.**
  `compare_refs` compared node sysname + id words but not `creation`. OTP's
  `CMP_NODES` (`utils.c:1714-1723`) compares node `ErlNode*` *entries* keyed by
  `(sysname, creation)`: for the same sysname it falls through to
  `RETURN_NEQ((AN)->creation < (BN)->creation ? -1 : 1)`, so two refs naming the
  same node NAME from different incarnations (a restart/reconnect bumps
  creation) are NOT equal and order by creation. Verified live against OTP
  29.0.1: two hand-crafted `NEWER_REFERENCE_EXT` refs with identical node atom +
  id words but creation 1 vs 2 give `R1 =:= R2 -> false`, `R1 < R2` (they print
  identically as `#Ref<15558.7>`). Single-node this was harmless (local refs are
  creation 0), but cross-node it was a latent ref-identity collision across a
  peer restart. FIX: `compare_refs` (and the `Ref` `Hash`) now compare `creation`
  as the second tier (after sysname, before id words), matching `CMP_NODES`.
  Safe for this-node refs because they are canonicalized to creation 0 before
  term comparison -- all local refs mint creation 0, and an inbound this-node
  ref that round-tripped through a peer has its stamped live creation stripped
  back to 0 at the distribution collect boundary (`dreamvm-distribution`
  `normalize_inbound_ref` + `is_this_node_roundtrip`), the analogue of OTP's
  `dec_is_this_node` decode-time internalization; a foreign node's creation is
  deliberately preserved there as real identity. Lock tests in `term.rs`
  (`ref_ordering_*` + the creation cases). OTP source: `utils.c:1714-1723`,
  `utils.c:2262-2287`, `external.c` `dec_is_this_node`.

  *Follow-on (separate lane, NOT bundled):* `compare_pids` / `compare_ports`
  drop `creation` the same way (their `pid_eq_creation_ignored` /
  `port_eq_creation_ignored` tests lock in the drop). The identical
  foreign-incarnation divergence applies; distinguishing pid/port incarnations
  has a much wider blast radius (process registry, links, monitors, every send
  target) and warrants its own lane with full cross-node acceptance validation.

- **`Term::atom(Atom)` index-0 collision. RESOLVED (v0.6 Chain T).**
  `Term::atom()` now packs `index=0, generation=UNTABLED_GEN` (0xFFFF).
  `dreamvm-types::classify` checks `a.generation() == UNTABLED_GEN` and
  returns `Type::Atom { specific: None }` (any atom, no slot pinned)
  instead of `Some(0)`, preventing false JIT guard matches against the
  real slot-0 atom. `AtomIndex::PartialEq` still delegates to the
  canonical string (ADR 0004), so equality of `Term::atom()` terms is
  correct. `UNTABLED_GEN` is exported from `dreamvm-term` for consumers
  that need to detect untabled atoms. Audit of all `.index()` call sites
  in `dreamvm-atom-table`, `dreamvm-bif-erlang/dispatch.rs`, and
  `dreamvm-types` confirmed no call site receives `Term::atom()`-produced
  atoms; the only hazard was in the JIT type lattice, now resolved.

- **Map representation choice.** RESOLVED: `Repr::Map(SortedMap)` for
  small maps (<=32 entries), `Repr::HamtMap(im::HashMap)` for large maps
  (>32 entries). See Deferred section for the full plan and known divergences.
- **Binary representation choice.** RESOLVED + EVOLVED: started as
  `Repr::Binary(Vec<u8>)`; arc B (2026-07-02) moved it to `Boxed::Binary(Arc<[u8]>)`
  so binaries are refc-shared (not byte-copied) on cross-process send -- matching
  OTP's refc-binary model. The binary-cloning
  perf issue is tracked in the post-mortem items below.
- **`Term` `Display` impl.** RESOLVED at v0.4 W0.
- **ETF round-trip real-fixture tests.** v0.6-IN. Trigger: when a
  `Term <-> erly_etf::Term` conversion consumer exists, wire it up and
  add the round-trip fixture under `dreamvm-test-fixtures`.

### Post-mortem follow-ups (v0.5 pickup)

Items deferred from v0.3/v0.4 that need v0.5 attention.

- **Per-process memory floor: X-register file** (post-mortem A).
  `Vec<Term>` length 1024 × `size_of::<Term>()`. PARTIALLY ADDRESSED by
  narrow-Term chunk N0 (ADR 0013): `Term` dropped 56 -> 32 bytes, so the
  1024-slot X-register file dropped 57 kB -> 32 kB and the young-heap floor
  shrank proportionally. The remaining gap to OTP's 8-byte `Eterm` (8 kB
  X-reg) is N3 (the tagged-`u64` flip). OTP packs tighter via tagged-pointer
  rep; v0.6-IN performance-parity continues through N1-N3.
- **Binary cloning on send** (post-mortem B). RESOLVED by arc B (2026-07-02):
  `Boxed::Binary` is now `Arc<[u8]>`, so send-to-N shares the bytes (an `Arc` bump
  per recipient) instead of N byte-copies -- OTP's refc-binary model (atomic
  refcount, shared bytes). Phoenix HTML
  broadcast = 10MB+ churn per send. v0.6-IN performance-parity gap.
- **No bigint** (post-mortem C). RESOLVED at v0.4 P2. `Repr::BigInt(BigInt)`
  added; arith BIFs auto-promote on `i64` overflow and demote back when result
  fits. `factorial(21+)` now works. `dreamvm-bif-jiffy` decode of out-of-range
  JSON integers also fixed (no longer silently falls back to Float).
- **`Repr::Map` sorted-key invariant enforced by convention, not
  type** (post-mortem item 1, original list). RESOLVED (v0.6 Chain T):
  `Repr::Map(SortedMap)` -- the `SortedMap` newtype has a private inner
  field constructable only via `SortedMap::new` (sorts + deduplicates)
  or `SortedMap::from_sorted` (asserts in debug builds). All direct
  `Repr::Map(vec![...])` construction sites audited and converted to
  `Term::map_from_pairs(...)` (73+ call sites across the workspace).

### v0.4 P1 open questions

- **Resource term ordering position. RESOLVED.** DREAM ranks
  `Repr::Resource` with references (rank 2): OTP implements NIF resources
  as magic references carrying the `_TAG_HEADER_REF` header, and
  `tag_val_def` maps them to `REF_DEF` (`erl_term.h:1452`), the same type
  tag ordinary refs use in `compare_terms` (`utils.c:2255`). Resources
  therefore sort after atoms (rank 1) and before funs (rank 3); within the
  rank an ordinary ref sorts before a resource, and resource-vs-resource
  ties break on `Arc`-pointer order. OTP does not expose resource-vs-ref
  ordering to Erlang's `<`/`>` operators (the C NIF model), so this is a
  deterministic DREAM-internal total order rather than an OTP-observable
  one. (The earlier rank-4/shared-with-Port note was superseded when the
  rank moved to refs; see `term_rank` and `resource_ranks_with_references`.)

- **Resource `Display` format.** LANDED at G2-prep. DREAM prints
  `#Resource<type_name>`. OTP stores NIF resources as magic references
  and prints them as `#Ref<...>`; DREAM uses an unambiguous DREAM-specific
  form because `ResourceRef` carries no numeric identifiers. This is an
  additive extension; pure-BEAM code does not inspect resource printing.
