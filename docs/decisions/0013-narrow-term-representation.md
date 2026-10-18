# 0013: Narrow `Term` representation (tagged immediate word)

Status: Accepted (amended by ADRs 0040, 0041, 0046, and 0049)
Date: 2026-06-12

## ADR 0049 amendment

ADR 0049 supersedes ADR 0046 and selects coallocated B5 as the sole physical
`RegionSetOwner` behind the execution word. B5 is a separate canonical
foundation boundary in one private audited module; it does not share this
decision's tagged-word unsafe allowance or transfer its evidence to a
collector, arena, or other algorithm.

The production Slice 5b switch also closes the owning-value transition begun
by ADR 0041. Every reachable running, stopped, detached, literal, public, and
durable runtime holder moves to `ExecutionWord`, the canonical Fragment, or an
exact named owner. The current owning `Term` remains historical implementation
state until that switch, not a conversion authority that C2 may retain.

## ADR 0046 amendment

The canonical audited-kernel exception in section 4 authorizes the tagged-word
representation only. It does not transitively authorize the separately owned
RegionSet allocation, projection, growth, relocation, or drop kernel selected
as a semantic boundary by ADR 0041.

ADR 0046 extended the same foundation-representation policy class to RegionSet
physical storage through a temporary evidence kernel. ADR 0049 supersedes that
authorization, selects B5, and deletes the rejected implementation, feature,
and tournament scaffolding. The word and owner remain separate audited
boundaries.

## ADR 0041 amendment

The as-built eight-byte `Term`, its immediate small-integer and atom encodings,
its private pointer projection, and its BEAM value semantics remain the current
implementation. ADR 0041 supersedes this document's assumption that the
owning tagged value is the final execution-storage type. The selected private
`ExecutionWord` is `Copy`, has no drop glue, and separates value movement from
storage ownership from its first production constructor. Legacy owning values
may survive only inside owner-level descriptors retained by a `RegionSet`,
Fragment, literal owner, or exact manifest. They cannot occupy registers,
roots, heap fields, messages, spills, or stopped continuations.

ADR 0041 also freezes the versioned execution-word, object-header, RegionSet,
root-adapter, Fragment, manifest, and deferred-family contracts. The historical
roadmap below remains the record of how the current tagged owner landed; the
[term and heap migration design](../design/term/term-heap-kernel-migration.md)
governs its replacement.

## ADR 0040 amendment

The as-built one-word `Term` and boxed pid, port, and reference disposition
remain in force. ADR 0040 supersedes this document's forward-looking dense
node-index/immediate-pid proposal, the direct-transparent-wrapper assumption,
and resolved question 6. The private boxed wrappers will instead distinguish
Internal values carrying a `VmIdentityDomain` from External values carrying a
complete canonical `erly-symbols` identity and live external-node lease.
Canonical erly projection remains lossless, and provenance does not become a
BEAM equality, ordering, hash, display, or wire field. The historical proposal
and N3 implementation notes below remain as the record of why the tagged-word
layout landed and why its unused pid/port tags were retired.

## Context

Three independent v0.6 substrate analyses, written on 2026-06-12 by
agents who did not coordinate, converged on a single root cause for
DREAM's perf gaps against C BEAM. They are the evidentiary spine of
this ADR:

- **fib 125x** (dispatch-loop profile, 2026-06-12; in git history).
  Pure call/recurse, no lists, no spawn, no bignum: it isolates the
  dispatch cost. *Measured* via temporary `AtomicU64` counters driven
  through the real `Vm`: **100% of fib's term clones are `Int` clones**
  (10.5 per non-leaf call, 2.5M total for `fib(25)`), each routed
  through `Term`'s manual `Clone`/`Drop` instead of a register move.
- **sieve 1513x** (list/GC hot-path profile, 2026-06-12; in git history,
  the ~12x list/GC tax above the 125x baseline). Every cons
  cell is an independent `Box::new` (`Repr::Cons(Box<(Term, Term)>)`,
  `term.rs:498`); GC root materialization *deep-clones* list spines; the
  liveness check is a structural `HashSet<&Term>` walking the spine
  (O(K)) instead of O(1) pointer identity.
- **248 kB/idle proc vs C BEAM 2.4 kB (~103x)** (per-proc memory budget,
  2026-06-12; in git history). Measured `size_of::<Term>() == 56`
  (the wide `Repr` enum). That 56-byte slot is ~7x OTP's 8-byte `Eterm`
  and multiplies *every* per-process term store: the 1024-slot
  X-register file is `1024 * 56 = 57,344` bytes, the 233-slot young heap
  floor is `233 * 56 = 13,048` bytes, plus mailbox, pdict, literals.

Together, the three measurements made the representation change a foundation
decision rather than a local optimization. This ADR owns that decision and its
required ADR-0008 differential validation.

### The single convergent fact

> `Term` is a **56-byte boxed enum value** (`#[repr(transparent)]` over
> `Repr`, `term.rs`) with a **manual `Clone`** and a **manual `Drop`**,
> not an immediate tagged machine word.

The manual `Drop` exists for a real reason (it walks long cons spines
iteratively to avoid a recursive stack overflow), but its mere
existence has two costs that hit *every* term, including small integers
that own no heap:

1. **It blocks `Copy`.** A type with `Drop` cannot be `Copy`. An
   `Int(i64)` (morally a register value) cannot be moved by
   `memcpy`; it goes through a `Clone` that is a `match` over ~20
   variants.
2. **It forces drop glue.** Every temporary `Term` that goes out of
   scope runs the `Drop` body's `matches!(self.0, Repr::Cons(_))` check,
   even when the value is an `Int`.

C BEAM has none of this. A small integer is an immediate tagged word
(`_TAG_IMMED1_SMALL`, `erl_term.h:84`); `make_small`/`is_small` are pure
bit ops (`erl_term.h:271-272`); `+`/`-` on two smalls is `is_both_small`
(`erl_term.h:289`) + tag-bit ALU with `__builtin_add_overflow`, fully
inlined into the instruction body (`arith_instrs.tab`), zero clones,
zero memory traffic.

### The OTP reference model (the design we mirror)

OTP's `Eterm` is a single machine word with a 2-bit primary tag
(`erl_term.h:70-75`):

| primary tag (2 bits) | meaning |
|----------------------|---------|
| `TAG_PRIMARY_HEADER` (0x0) | boxed-object header word, on the heap |
| `TAG_PRIMARY_LIST`   (0x1) | the word is a cons pointer (CAR/CDR follow) |
| `TAG_PRIMARY_BOXED`  (0x2) | the word is a pointer to a boxed object |
| `TAG_PRIMARY_IMMED1` (0x3) | the value is inline; sub-tag decides what |

Within `IMMED1` a 4-bit tag (`erl_term.h:81-84`) selects `PID`, `PORT`,
`SMALL`, or an `IMMED2` escape; `IMMED2` (`erl_term.h:88-90`) selects
`ATOM`, `NIL`, `CATCH`. So small int, atom, nil, *local* pid, and
*local* port are all immediate words. Cons, tuple, map, bignum, float,
binary, fun, **and reference** are tagged pointers into the process heap
(REF is a header subtag, `erl_term.h:106/136`, not an immediate).

Two decisive OTP facts shape DREAM's design:

1. **A local pid/port is immediate because the node is implicit (the
   local node) and the value is just `id`+`serial` bits**
   (`erl_term.h:646-656`: `_PID_NUM_SIZE 28`, `_PID_SER_SIZE` fills the
   rest of the data word). An *external* pid is a boxed `external_thing_`
   carrying an `ErlNode*` (`erl_term.h:1137-1140`); the `ErlNode` holds
   `sysname` (the node-name atom) + `creation`
   (`erl_node_tables.h:217-221`).
2. **The remote-node "channel number" is a dense integer index**:
   `erts_channel_no_to_dist_entry(Uint)` (`erl_node_tables.h:249`), and
   the channel number is the dense `atom_val(sysname)`: the node name
   atom's table index. OTP reuses the atom index as the node index; it
   does not invent a separate identity.

This second fact is the lever this ADR exploits to make DREAM's
pid/port immediate *without* forking erly identity (see Decision §2).

### The ADR-0004 constraint (load-bearing)

ADR 0004 ("Identity types live once") forbids forking the identity
types. `dreamvm-term` *wraps* the canonical `erly-symbols` types; it
does not redefine identity. The current shapes:

- `dreamvm_term::AtomIndex` (`atom_index.rs:56-62`) carries the
  canonical `erly_symbols::Atom` (an `Arc<str>`) **plus** a packed `u64`
  (24-bit table index + 16-bit generation, `atom_index.rs:45-55`). The
  packed index is immediate-friendly; the `Arc<str>` is not. So even an
  *atom* `Term` is 56 bytes today: it stores both the Arc and the u64.
- `erly_symbols::Pid` (`pid.rs:29-38`) = `{ node: Atom, id: u32,
  serial: u32, creation: u32 }`. The `node: Atom` (`Arc<str>`) is a heap
  pointer.
- `erly_symbols::Port` (`port.rs:22-29`) = `{ node: Atom, id: u64,
  creation: u32 }`.
- `erly_symbols::Ref` (`reference.rs:49-57`) = `{ node: Atom,
  creation: u32, ids: [u32; REF_MAX_IDS=5] }`. **160 bits of `ids`
  alone**: a ref cannot fit in one immediate word even locally, which
  is exactly why OTP keeps refs boxed (`REF_SUBTAG`).

ADR 0004 §"What this does not say" reserves the representation/identity
split for exactly this: *"DREAM does not commit to using the canonical
identity as the in-VM representation. The wrapper exists precisely so
DREAM can pack the value densely for hot-path dispatch. Identity is
observable; representation is not."* The narrow `Term` is a storage
decision below the identity layer.

## Decision

Replace the 56-byte `#[repr(transparent)] Term(Repr)` enum with a
**tagged 64-bit word `Term`**: a single `u64` where the immediate-able
BEAM values are encoded inline in the word's bits, and every other value
is a tagged pointer to a boxed payload. This mirrors OTP's `Eterm` model
adapted to Rust's pointer-provenance rules.

We reject NaN-boxing (DREAM is integer/list/message-bound, not
float-bound; NaN-boxing optimizes the wrong case and carries strictly
more complexity for no upside here; see Alternatives A). We reject
"shrink the enum and stop there" as the *end state* (it leaves the
dispatch and GC axes untouched; see Alternatives B) while adopting it
as a *mandatory stepping stone* (Roadmap chunk N0).

### 1. Representation and tag layout

`Term` becomes a single `u64`. Heap payloads are at least 8-byte
aligned, so the low 3 bits are a primary tag, mirroring OTP's split:

| low 3 bits | name | payload in the remaining 61 bits |
|------------|------|----------------------------------|
| `000` | **boxed** | the word, tag masked off, is a `*const BoxHeader` to a heap payload (bignum, float, tuple, map, binary, bitstring, fun, resource, **ref**, match-context). First word of the payload is a header discriminant (OTP's `TAG_PRIMARY_HEADER` boxed-object model). |
| `001` | **cons** | the word, tag masked off, is a `*const [Term; 2]` (CAR, CDR). Separate tag so list traversal never reads a header word: OTP's `TAG_PRIMARY_LIST`. |
| `010` | **small int** | bits `[63:3]` carry the sign-extended integer. Canonical admission uses OTP's `i60` range `[-2^59, 2^59-1]`; integers outside it box as `BigInt`. The selected three-bit tag layout leaves spare payload capacity, which is not an additional admitted integer range (`erl_term.h`, `SMALL_BITS` and `MAX_SMALL`). |
| `011` | **atom** | bits `[63:3]` carry the 24-bit atom table index + 16-bit generation (the existing `AtomIndex.packed` low 40 bits). The canonical `Atom` (`Arc<str>`) is recovered through the atom table: the lossy-reverse direction ADR 0004 documents. |
| `100` | **pid** | bits `[63:3]` carry `{ node_index:24, serial:16, id:21 }` for a node-local-or-remote pid whose node fits the dense node-index table (see §2). Pids that do not fit fall back to a `000`-boxed `Pid`. |
| `101` | **port** | bits `[63:3]` carry `{ node_index:24, id:37 }`. Out-of-range ports box. |
| `110` | **nil / small immediates** | a 4-bit secondary tag in bits `[6:3]` selects `nil` (`[]`), `non_value` (the `THE_NON_VALUE` sentinel, OTP `erl_term.h`), and small literal atoms reserved for hot constants (`true`/`false` may be encoded as atom-tag instead; decided at impl time). Mirrors OTP's nested `IMMED2`. |
| `111` | reserved | future immediates (e.g. a future small-float-fast-path if a float-bound workload ever appears). |

`Float` is **boxed** (`000`): DREAM is not float-heavy, boxing it costs
nothing on the named workloads, and it avoids NaN-boxing entirely.
Revisit only if a float-bound v0.6 workload appears (none on the
horizon).

The 24-bit `node_index` width matches `AtomIndex`'s index field exactly
(`atom_index.rs:28`, `INDEX_BITS = 24`), because the node index *is* the
node name atom's table index (§2).

### 2. Per-variant immediate/boxed disposition

| BEAM value | disposition | why |
|------------|-------------|-----|
| small int (`i60`) | **immediate** | the measured fib lever; OTP `_TAG_IMMED1_SMALL` |
| atom | **immediate** (packed index) | OTP `_TAG_IMMED2_ATOM`; index already exists |
| nil | **immediate** | OTP `_TAG_IMMED2_NIL` |
| `non_value` sentinel | **immediate** | OTP `THE_NON_VALUE`; never a real BEAM term |
| **local/dense-node pid** | **immediate** | see below: this ADR's sharpest call |
| **local/dense-node port** | **immediate** | same mechanism as pid |
| cons | **tagged pointer** (`001`) | enables the C4 arena + pointer-identity GC |
| bignum, float, tuple, map (flat + HAMT), binary, bitstring, fun, resource, **ref**, match-context | **boxed** (`000`) | OTP boxes all of these; refs are 160-bit, cannot be immediate |

#### The pid/port decision (OVERRIDE of the Proposed draft)

**Decision: local pids and ports become immediate from the first cut,
via a dense node-index table in `dreamvm-term`. Refs stay boxed.**

The Proposed draft deferred pid/port/ref to "boxed in the first cut" and
flagged immediate pids as a later ADR-0004-coordinated change. This ADR
**overrides that**, because the research shows the dense node index is
*already available without any erly fork*, and deferring it would (a)
leave per-proc pid storage and the recurring ref-normalize shims
unfixed, and (b) force a *second* disruptive whole-VM `Term` migration
later. The mandate explicitly invites the larger change when it yields
the better design; this is that case.

The mechanism, ADR-0004-preserving:

1. **A node-name is an atom.** `erly_symbols::Pid.node` is an `Atom`.
   DREAM already assigns every atom a dense 24-bit table index
   (`AtomIndex`). So the node name already *has* a dense small-integer
   handle: this is precisely OTP's `atom_val(sysname)` channel number
   (`erl_node_tables.h:249`). No new identity, no new counter.
2. **`dreamvm-term` gains a node-index packing helper** that, given a
   `Pid`/`Port`, looks up the node atom's index and packs
   `{ node_index, serial, id }` (pid) or `{ node_index, id }` (port)
   into the immediate word: the *same* "wrap-with-in-VM-packing"
   pattern `AtomIndex` already uses for atoms (`atom_index.rs`). The
   `creation` field is **not** stored in the immediate word: a live node
   has a single current `creation` per `(node, generation)`, recoverable
   from the node table the same way the `Arc<str>` is recovered for an
   atom. (Stale-creation external pids that do not match the current
   table entry box as a `000` `Pid`, exactly as OTP boxes external
   pids.)
3. **Reconstruction is lossy-reverse, same as atoms.** `Term -> Pid`
   rebuilds the canonical `erly_symbols::Pid` by recovering the node
   `Atom` from the node-index table and the `creation` from the
   node-table entry. Identity comparison, ordering, `pid_to_list/1`,
   ETF encoding, and the dist wire format all go through the canonical
   `erly_symbols::Pid`, unchanged. The immediate is storage, not
   identity (ADR 0004).
4. **This retires the "dense channel-number index space" backlog item**
   (`backlog.md` "Dense channel-number index space"): DREAM's current
   `(shard_id<<20)|local` packing diverges from OTP's dense
   `atom_val(sysname)`; this ADR makes the node index *be* the atom
   index, which is the dense monotonic space OTP uses, fixing
   `pid_to_list`/`port_to_list`/`list_to_*` round-tripping as a
   consequence.
5. **It also collapses the ref-normalize shims** (plan.md "Id-word table
   keying"): once pid/port identity in-VM keys on the dense packed word
   (creation recovered from the node table, not stored per value), the
   timer/monitor/alias tables key on id-words alone (the OTP posture),
   and the three `normalize_*_for_lookup` shims dissolve. (Refs stay
   boxed, but their *table keying* normalizes the same way once
   creation is table-derived.)

**Refs stay boxed.** `erly_symbols::Ref` carries `[u32; 5]` ids (160
bits): it cannot be an immediate even locally, and OTP itself boxes
refs (`REF_SUBTAG`, a header tag). The Proposed draft's grouping of
"pid/port/ref" together was imprecise; the data and OTP both separate
ref (boxed) from pid/port (immediate). This is a correction, not a
scope cut.

ADR-0004 invariant check: no identity type is forked. `AtomIndex`,
`Pid`, `Port`, `Ref` continue to wrap their `erly_symbols` originals.
The node-index table is the *exact same* "in-VM packed handle over a
canonical identity" pattern ADR 0004 already blesses for atoms, applied
to the node atom inside a pid/port. Identity stays canonical in erly;
representation stays dense in DREAM.

### 3. Magic references: folded into this redesign

**Decision: fold magic-ref support into the Term redesign. A
`reference()` returned by `ets:match_spec_compile/1`, `re:compile/1`,
`binary:compile_pattern/1`, and zlib stream handles becomes a real
boxed ref whose payload carries an opaque resource handle, not a
`Repr::Resource`.**

Today these return `Repr::Resource` where OTP returns a magic
`reference()`: an observable divergence via `is_reference/1` and
`ets:is_compiled_ms/1` (`backlog.md` "ETS compiled match-spec must be a
magic ref"; `counters.rs:35`). OTP implements magic refs as references
that carry the `_TAG_HEADER_REF` header *plus* a magic binary payload
(`erts_db_make_match_prog_ref` / `erts_mk_magic_ref`): they `is_reference`
true, compare and order as refs, but hold a NIF-internal pointer.

The new boxed-ref payload makes this natural:

- The `000`-boxed `Ref` payload gains an optional `magic: Option<Magic
  Payload>` slot (or a distinct `MagicRef` header subtag). A magic ref's
  `erly_symbols::Ref` identity (node/creation/ids) makes it
  `is_reference/1`-true and ref-ordered; the side payload (the compiled
  match program, the regex, the compiled pattern, the zlib stream) hangs
  off a `dreamvm-term`-side `Ref -> payload` side table keyed by the
  ref's id-words, mirroring OTP's magic-binary association.
- This is **one cross-cutting work item** (the backlog already says so):
  the ref allocator threads into the ETS/re/binary/zlib BIF dispatch
  convention, and the session-scoped `Ref -> program` store lives beside
  the magic payload table.

It folds in *because* it touches the same machinery this ADR builds: the
boxed-ref payload, the ref allocator, and the id-word table keying (§2.5)
are all in flight here. Keeping it separate would mean designing the
boxed-ref payload twice. The magic-ref chunk is sequenced after the
boxed-ref variant lands (Roadmap chunk N5).

### 4. Unsafe posture: canonical narrow path, not a dual-maintained feature gate

**Decision: `dreamvm-term` blesses a narrow, audited `unsafe` kernel as
the CANONICAL representation. `#![forbid(unsafe_code)]` relaxes to
`#![deny(unsafe_code)]` with a single `#[allow(unsafe_code)]` module
(`tagged.rs`) holding the tag/untag/deref primitives. There is no
permanent safe-enum fallback maintained in parallel.**

This OVERRIDES the Proposed draft's "land behind an ADR-0009 feature
gate, keep the safe boxed-enum as the default forever, dual-maintain
both paths." Reasoning, weighed against the disciplines:

- **ADR 0009's model is for swappable *algorithms*, not a foundation
  *representation*.** Its examples (arena copy phase, threaded dispatch,
  SIMD eq, linked-list mailbox) are all cases where a safe and an unsafe
  implementation of the *same data shape* coexist and a `Vec`-vs-arena
  choice is genuinely operator-meaningful. The narrow `Term` is not
  that: it is a *different in-memory encoding of the foundation type*
  with byte-identical observable semantics. ADR 0009 §3 requires
  "identical public API on both paths"; a `u64` `Term` and a 56-byte
  enum `Term` have the same public API but *fundamentally different
  internals* threaded through every register, heap slot, and BIF: you
  cannot keep both alive without forking the entire term layer.
- **Dual-maintaining two complete `Term` implementations is the exact
  half-baked-abstraction / reader-cost tax the simplicity discipline
  forbids.** `term.rs` is ~3000 lines of `Clone`/`Drop`/`Ord`/`Eq`/
  `Hash`/`Display`/ETF. Maintaining a safe-enum twin in lockstep with
  the tagged-word version, forever, for a representation whose whole
  point is to *replace* the enum, is a costume abstraction. The simpler,
  truer design is one canonical narrow representation.
- **The measurement gate is still honored, via the stepping stone.**
  ADR 0009's load-bearing requirement is "don't add unsafe without
  benchmark evidence." We satisfy it differently and more rigorously:
  the mandatory shrink-the-enum stepping stone (chunk N0, *safe*) banks
  the memory axis and re-measures the *residual* dispatch/GC payoff
  before the unsafe kernel lands, so the unsafe is entered with measured
  evidence of exactly what it buys. If the residual does not clear a
  meaningful bar, the unsafe does not land and the stepping stone is the
  banked outcome.
- **The unsafe kernel is tiny and auditable.** It is the
  tag/untag/deref/alloc/dealloc primitives in one module, behind safe
  constructor/accessor wrappers, with Strict-Provenance idioms, Miri in
  CI, and a property-test suite asserting the narrow `Term`'s
  `Ord`/`Eq`/`Hash`/ETF are byte-equal to a *reference oracle* (the
  pre-migration enum's behaviour, captured as golden vectors), matching
  the same equivalence discipline ADR 0009 §6 prescribes, applied against a
  frozen oracle rather than a live dual build.

This is a genuine stewardship call and it is made deliberately: the
narrow `Term` is worth the first canonical foundation-tier unsafe,
because the perf evidence (three converging analyses) is overwhelming
and the alternative (a permanent dual-maintained foundation type)
violates simplicity harder than a well-audited 200-line unsafe kernel
violates the safe-default posture.

**ADR 0009 amendment (consequence).** ADR 0009 §"What this does not say"
states it "does not lift `#![forbid(unsafe_code)]` from the foundation
crates (`dreamvm-term`, ...) absent a specific feature gate." This ADR
amends that: `dreamvm-term` carries a canonical, audited `unsafe` module
governed by *this* ADR (Miri + property-oracle + the measurement-gated
stepping stone), not by a runtime feature flag. ADR 0009's feature-gate
model remains the rule for the *other* applicants (gc arena, threaded
dispatch, mailbox): C4's arena still lands behind `dreamvm-gc/
unsafe-arena` per ADR 0009, because there the safe `Vec` path is a
genuine algorithmic alternative. A short amendment note is added to ADR
0009 pointing here.

**The `os:putenv`/`os:unsetenv` consequence (settles a plan.md open
question).** Rust edition 2024 made `std::env::set_var`/`remove_var`
`unsafe fn`, and the workspace `forbid(unsafe_code)` blocks `os:putenv/2`
+ `os:unsetenv/1`. That is a *different* axis from this ADR's perf-unsafe
(it is OS-primitive-unsafe in a BIF crate, not representation-unsafe in a
foundation crate), but this ADR settles the *governing posture* the
plan.md question asked for: **a narrow, audited, per-crate
`forbid`->`deny` + documented-wrapper allowance is the sanctioned DREAM
pattern for unavoidable `unsafe`, distinct from ADR 0009's perf gate.**
The BIF-tier OS wrappers (`os:putenv`, signals, process title) adopt the
same shape this ADR establishes for `dreamvm-term`: `#![deny(unsafe_code)]`
+ a single audited `#[allow(unsafe_code)]` wrapper with documented
preconditions, no perf-benchmark requirement (it is a correctness/OS
boundary, not a perf path). That unblocks the `os:putenv`/`unsetenv`
family. (The mechanical landing of those BIFs remains its own small
chunk; this ADR provides the posture decision they were blocked on.)

## Consequences

### Wins (per axis, with the evidence each attacks)

- **Dispatch (the 125x lever).** Immediate small ints clone as a word
  move with no drop glue, removing the *measured* dominant cost (100% of
  fib's clones are `Int` clones). Paired with the banked A1-A3 wins this
  makes small-int arithmetic a register operation. (dispatch doc rank 1.)
- **GC (the sieve lever).** With cons cells as `001`-tagged pointers into
  a per-process arena (the C4 follow-on, ADR-0009-gated), GC root
  materialization records addresses instead of deep-cloning spines, the
  liveness check becomes an O(1) pointer-range test, and `get_list`
  returns pointers instead of cloning. This ADR is the *enabling*
  tagged-cons-pointer representation; the arena is C4. (list/GC doc
  ranks 1-3.)
- **Memory (the 7x lever).** `size_of::<Term>()` drops 56 -> 8. The
  X-register file drops 57 kB -> 8 kB; the 233-slot heap floor drops
  13 kB -> ~1.9 kB (toward OTP's word-faithful ~1.86 kB). Every mailbox
  slot, pdict entry, and literal operand shrinks proportionally. Pids
  and ports stop carrying an `Arc<str>` node atom each (a further
  per-value win the Proposed draft left on the table). (memory doc
  ranks 1-3.)
- **OTP fidelity gains, not just parity.** Immediate local pids/ports
  match OTP's `_TAG_IMMED1_PID`/`PORT`; the dense node index *is* OTP's
  channel number; magic refs become real `is_reference/1`-true refs.
  Three current divergences (dense channel space, magic-ref class,
  pid/port packing) close as a *consequence* of the redesign.

### Costs and risks (accepted)

- **Workspace-wide blast radius.** `Term` is the foundation type every
  runtime crate depends on. Constructors (`Repr::Int(n)`,
  `Term(Repr::Cons(...))`) are scattered across the workspace and become
  constructor-function calls. Single-file, whole-VM; cannot parallelize
  with any other `Term`-touching work. **Mitigation:** the stepping
  stone (N0) and the constructor-wrapping pre-pass (N1) convert every
  call site to go through `Term::int()`/`Term::cons()` *before* the
  representation flips, so the flip itself touches only `term.rs`.
- **First canonical foundation-tier `unsafe`.** Accepted deliberately
  (see §4). **Mitigation:** smallest-possible kernel, Strict Provenance,
  Miri in CI, property-oracle against frozen golden vectors.
- **Strict Provenance / Miri (the subtlest correctness risk).** Rust's
  pointer model (Strict Provenance, stable since 1.84; toolchain pinned
  at 1.92) requires that a pointer round-tripped through an integer
  preserve provenance. Naive `ptr as usize | tag` then `(word & !MASK)
  as *mut T` is **provenance-losing and Miri-flagged**. The correct
  idiom is `ptr.map_addr(|a| a | tag)` to tag and
  `ptr.with_addr(word & !MASK)` (or `expose_provenance` /
  `with_exposed_provenance` if exposure semantics are required) to
  untag, so the address dance stays sound. Designed in from the first
  line of `tagged.rs`, not retrofitted. CI runs `cargo +nightly miri
  test` on `dreamvm-term`.
- **The differential-oracle bill (ADR 0008).** Observable term semantics
  (BEAM total ordering, `=:=`/`==`, `Hash`, `~p`/`~w`, ETF wire
  encoding, mailbox ordering) must be **byte-identical** before and
  after. Every committed `.beam` fixture must produce the same result
  terms; the differential oracle against the pinned OTP (29.0.1) is the
  bar. A bug in the encode/decode layer is a silent BEAM divergence:
  the exact failure class ADR 0008 exists to catch.
- **Bignum/float boxing churn.** `Float(f64)` becomes boxed.
  `factorial` (currently 0.68x, *faster* than C BEAM, bignum-bound) must
  not regress from extra box indirection on the bignum path. Bench it
  explicitly; it is the one workload DREAM currently wins.
- **Pid/port immediate edge cases.** Stale-creation external pids and
  node atoms evicted from the dense table must box gracefully (the
  `000`-`Pid` fallback). The fallback path must be tested against the
  differential oracle so a boxed pid and an immediate pid for the *same*
  identity compare/print/encode identically.
- **Canonical Small admission.** The selected three-bit tag has an `i61`
  payload, but canonical integers use OTP's `i60` Small range. The former
  claim that wider admission is unobservable is incorrect: two separate
  runtime conversions of `2^59` produce distinct boxed objects under
  `erts_debug:same/2`, and boxing contributes to heap-limit accounting.
  Pinned OTP 29.0.5 `beam_debug.c::erts_debug_same_2` compares the original
  term words; `erl_term.h` fixes the Small range. Constructors, imports,
  persistent semantic validation and native result guards share that range.
  The physical tag layout and audited allocation kernel remain selected.

## Alternatives considered

### A. NaN-boxing (store non-floats in `f64` NaN bit patterns)

**Rejected as the primary scheme.** DREAM is not float-heavy (the named
v0.6 workloads, fib, sieve, ring, gen_server, and Phoenix, are
integer/list/message-bound); NaN-boxing optimizes the float-fast-path at
the cost of routing *every other value* through NaN-pattern encode/
decode. It still carries a GC-managed pointer in the payload bits, so it
inherits all the Strict-Provenance complexity of low-bit tagging *plus*
f64-bit-pattern bookkeeping, for no float upside. Low-bit tagging maps
cleanly onto OTP's own `Eterm` model, keeping DREAM aligned with the
reference it must match. NaN-boxing has no OTP analog.

### B. Keep the enum, shrink it by boxing the rare large variants

The cheapest partial: box `BigInt`, `Tuple`, `HamtMap` to drop
`size_of::<Repr>()` toward ~16 bytes with no `unsafe`, no provenance,
no flag-day. **Adopted as a mandatory stepping stone (chunk N0), not as
the end state.** It halves the memory axis (recovering most of the 7x
heap/X-reg bloat) but does *not* make small ints `Copy` (the enum still
has a manual `Drop` for the cons spine, so the dispatch data-movement tax
survives) and does *not* enable arena cons cells or pointer-identity GC.
It is a real down payment on the memory axis and the de-risking
measurement vehicle for the unsafe kernel. It is *not* a substitute for
the tagged word on the dispatch/GC axes.

### C. Per-process arena only, keep the wide enum

Bump-allocate cons cells without narrowing `Term`. Attacks sieve's
allocation layer but leaves the 56-byte width and the non-immediate
small-int dispatch tax untouched, and it needs `Term` to hold an arena
pointer, most of the narrow-`Term` machinery anyway. Rejected as a
standalone first step; it is the C4 follow-on, correctly sequenced
*after* this ADR.

### D. Single `u64` vs a `{ u64, ... }` struct

Considered keeping one common boxed payload (pid/port/ref) inline in a
16-byte struct. **Rejected in favour of a bare `u64`:** §2's dense
node-index makes pid/port *immediate*, so the motivation for inlining
them vanishes; ref is the only remaining "common boxed" case and it is
genuinely 160-bit (must box regardless). A bare `u64` gives the full 7x
memory win and true `Copy`-ability for immediates. (Resolves the
Proposed draft's open question #4.)

## Implementation roadmap (each chunk ADR-0008-oracle-gated)

Ordered; every chunk lands green on the full `.beam` fixture suite + the
differential oracle against OTP 29.0.1 (byte-identical result terms,
ordering, equality, hash, `~p`/`~w`, ETF). No flag day.

- **N0: Shrink-the-enum stepping stone (SAFE, mandatory).** Box the
  rare large `Repr` variants (`BigInt`, `Tuple` if not already, `HamtMap`)
  to drop `size_of::<Repr>()` 56 -> ~16 bytes. No `unsafe`, no
  provenance, individually revertable. Re-run `scripts/perf-process-density.py`
  to bank the memory win and re-measure the *residual* dispatch/sieve
  deltas, so N3 is entered with measured evidence of exactly what the
  unsafe buys (the ADR-0009 measurement-gate substitute, §4). *Oracle:
  green by construction (no semantic change).*

- **N1: Constructor-wrapping pre-pass (SAFE).** Route every `Term`
  construction/inspection site across the workspace through
  `Term::int()` / `Term::atom()` / `Term::cons()` / `Term::pid()` / ...
  accessor+constructor functions instead of naked `Repr::` patterns.
  Pure mechanical refactor; isolates the representation flip (N3) to
  `term.rs` alone. *Oracle: green by construction.*

- **N2: Node-index table in `dreamvm-term` (SAFE).** Add the dense
  node-index pack/unpack helpers (node atom index <-> in-VM node index),
  the creation-recovery lookup, and the `Pid`/`Port` <-> packed-word
  conversions, *as safe code on top of the still-wide enum*, validated
  in isolation. This also lands the dense-channel-number fix for
  `pid_to_list`/`port_to_list` round-tripping (retires that backlog
  item) and begins collapsing the ref-normalize shims (creation becomes
  table-derived for keying). *Oracle: pid/port/ref `to_list`/`from_list`
  + dist round-trip fixtures.*

  **Later implementation note:** this table never became part of `Term` or a
  runtime service. Pids and ports remain boxed, immediate atoms use the
  process-wide immutable atom registry, and conversion BIFs resolve remote node
  slots through the VM atom table directly. The unused `NodeIndexTable`,
  `PackedWord`, and generation-packing helpers were removed before 1.0 rather
  than preserved as a speculative public API.

- **N3: The tagged-word `Term` (UNSAFE kernel, canonical). LANDED.** Flip
  `Term` from the enum to the tagged `u64`. The audited `tagged.rs`
  unsafe module (tag/untag/deref/box-alloc/box-dealloc with Strict/Exposed
  Provenance: `map_addr` / `expose_provenance` / `with_exposed_provenance_mut`,
  no int-to-ptr casts), behind safe wrappers; `Drop` frees boxed/cons
  (cons spine walked iteratively via a `mem::forget` ownership dance),
  immediates are no-op; `Clone` is an immediate word-copy / boxed deep-clone /
  iterative cons rebuild. Immediate small int (`i61`) / nil / non_value;
  `001`-tagged cons pointer; everything else `000`-boxed. `#![forbid]` ->
  `#![deny]` + the one allow-module. Miri-gated; the frozen golden-vector
  oracle (`tests/golden/term_golden.txt`) replays the BEAM-observable
  projections. *Oracle: the full ADR-0008 differential pass: the gating
  bar for the whole ADR.*

  **N3-as-built deviation: atom / pid / port stayed BOXED, not immediate.**
  Section 1's `0b011` atom / `0b100` pid / `0b101` port immediate tags are
  reserved-unused as built. The immediate-atom design (section 1.3) and
  immediate-pid/port design (section 2) both assume the canonical
  `Arc<str>` / node `Atom` + `creation` is recoverable from the packed word
  via the atom table / `NodeIndexTable` "lossy-reverse" path. But `Term`'s
  `Eq`/`Ord`/`Hash`/`Display` are **table-free trait impls**, DREAM has **no
  process-global index -> `Arc<str>` registry** (`dreamvm-atom-table` is a
  per-runtime sharded instance whose `n(index)` needs `&self` and returns
  `None` for stale generations), and atom identity is string-based (ADR
  0004). The frozen oracle proves the gap: two distinct atoms packed at the
  same `index=0, generation=0` would collapse to one immediate word,
  breaking `atom_a != atom_b` / `atom_a < atom_b`. So every identity type
  carrying a node `Arc<str>` (atom, pid, port, and ref, always boxed)
  stays a `000`-boxed payload for N3. This is reversible and invisible to
  consumers (the projection model): a future additive chunk that builds the
  global atom registry the ADR presupposes can make atom/pid/port immediate
  with **zero downstream churn**. The headline levers: **immediate small
  int** (100% of fib's measured clones) and **`size_of::<Term>() == 8`** for
  every term, land regardless; the deferred atom/pid/port-immediate
  dispatch micro-wins are off the fib critical path. The dense-channel-number
  / `pid_to_list` round-trip fix and the ref-normalize-shim collapse remain
  banked from N2 (they key on the packed word independently of whether the
  pid/port `Term` itself is immediate).

  Atom terms later became immediate through a process-wide immutable canonical
  atom registry, without using the generation-bearing VM table slot described
  in the original design. Pids, ports, and refs remain boxed. The unused dense
  node table and packed pid/port helpers were subsequently removed; conversion
  BIFs resolve remote node slots through the VM atom table instead.

  **Must not overlap the in-flight bit-binary work** (chunks 1-4 landed;
  remaining chunks 5/6 touch `Repr::Binary`/`BitBinary`): sequence
  bit-binary chunk 5 either fully before N3 or after N3, never during
  (both edit `Term`). N3's boxed-payload set explicitly includes the
  `BitBinary` variant so the bit-binary representation is accommodated by
  construction.

- **N4: Bignum/float boxing perf guard.** Bench `factorial` and the
  bignum arithmetic path; confirm no regression from boxed `Float`/
  `BigInt` indirection. If `factorial` regresses past its 0.68x, revisit
  inlining a small-float fast path in the reserved `111` tag. *Oracle:
  factorial fixture + criterion.*

- **N5: Magic refs (folded in, §3).** The boxed-ref payload gains the
  magic-payload slot + the `Ref -> program` side table; `ets:match_spec_
  compile`, `re:compile`, `binary:compile_pattern`, zlib stream handles
  return real `is_reference/1`-true refs. Retires the magic-ref backlog
  item. *Oracle: `is_reference/1` + `ets:is_compiled_ms/1` + the re/
  binary/zlib type-test fixtures.*

- **(follow-on, separate ADR-0009 gate) C4: Arena cons cells.** With
  the `001`-tagged cons pointer established, bump-allocate cons cells on
  a per-process arena + reference-based GC roots + pointer-identity
  liveness, behind `dreamvm-gc/unsafe-arena` per ADR 0009 (measured
  evidence). Not part of this ADR; this ADR is its enabling
  representation. *Oracle: GC reduction-count + sieve fixtures.*
  **Shipped in two slices.** The slab pool
  (`docs/design/term/c4-cons-arena.md`) eliminated per-cons malloc/free while
  preserving RAII cons ownership. The copying collector described in
  `docs/crates/dreamvm-gc.md` owns the per-process young cons heap and uses a
  Cheney reachability trace: `Term::Drop` does not free arena cons cells,
  `Term::Clone` copies the word, and the collector reclaims dead from-space in
  bulk. Boxed payloads remain non-moving RAII allocations. The
  pointer-relocation discipline (the
  forwarding mark reuses the reserved `0b111` primary tag in the
  from-space `head` word; re-tagged to-space pointers synthesized via
  `expose_provenance`, never bit-copied across a relocation) extends
  this ADR's `tagged.rs` provenance kernel.

The ordering banks the safe wins (N0-N2) first, isolates the unsafe flip
to one file (N1), enters the unsafe with measured evidence (N0), and
folds the OTP-fidelity gains (dense node index, magic refs) into the
redesign rather than scheduling them as separate disruptions.

## Resolved open questions (from the Proposed draft)

1. **Stepping stone first?** **YES, mandatory** (chunk N0). Not optional.
2. **First foundation-tier `unsafe`?** **YES, canonical** (not a
   dual-maintained feature gate): §4, with the ADR 0009 amendment.
3. **Tagged `u64` vs NaN-boxing?** **Tagged `u64`** (Alternative A).
4. **Bare `u64` vs struct?** **Bare `u64`** (Alternative D; the dense
   node-index removes the struct's motivation).
5. **Sequencing vs multi-scheduler (C6)?** C6 is crate-disjoint
   (`dreamvm-sched`'s `Environment`, not `Term`) and runs in parallel;
   N0-N5 serialize the interp/term lane. Bank A1-A3 first (already done),
   keep C6 parallel.
6. **Immediate local pid/port?** **YES, from the first cut** (§2): the
   sharpest override of the Proposed draft. Refs stay boxed (160-bit;
   OTP boxes refs too).
