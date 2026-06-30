# Substrate optimization roadmap (synthesis of the five analyses)

Single dependency-ordered, wave-by-wave roadmap that merges the five
substrate analyses that landed independently on 2026-06-12. Its job is
*sequencing*, not re-derivation: each chunk below cites the source doc
that owns its detail and magnitude. The five sources:

- Dispatch-loop profile (2026-06-12, git history) -- fib 125x;
  data-movement root cause; the six ranked dispatch costs + a
  recommended single-stream sequence.
- Per-proc memory budget (2026-06-12, git history) -- 248 kB/proc vs
  C BEAM 2.4 kB; `size_of::<Term>() == 56`; four ranked reductions.
- List/GC hot-path profile (2026-06-12, git history) -- sieve 1513x;
  per-cons `Box::new`; GC targets A-D.
- `docs/design/scheduler-environment-decomposition.md` -- the
  multi-scheduler prerequisite; eight `Environment`-sharing chunks.
- `docs/design/bit-level-binary-representation.md` -- bit-granular
  bitstrings; five chunks (1-5) plus a refc/zero-copy follow-on (6).

The adjudicated v0.6 perf bar (`scripts/perf-throughput.sh`; the 2026-06-12
numbers below, current state in `docs/process/perf-status.md`): factorial 0.68x **PASS**
(bignum-bound, tells us nothing about dispatch); gen_server 17.5x, ring
98x, fib 125x, sieve 1513x **FAIL**; per-idle-process resident floor
248 kB vs 2.4 kB. This roadmap is the plan to close the four FAILs.

---

## 1. The convergent root cause

Three independent analyses -- dispatch (fib), memory (spawn RSS), and
list/GC (sieve) -- written by three agents who did not coordinate, all
land on **the same single fact**:

> `Term` is a **56-byte boxed enum value** with a **manual `Clone`** and
> a **manual `Drop`**, not an immediate tagged machine word.

The consequence compounds across all three axes simultaneously:

- **Dispatch (fib 125x).** 100% of fib's term clones are `Int` clones --
  10.5 per recursive call -- and *every one* routes a small integer
  through `Term`'s manual `Clone`/`Drop` glue instead of a register
  move. C BEAM smalls are immediate tagged words; `+`/`-` is tag-bit ALU
  inlined into the instruction (dispatch doc, rank 1, *measured*).
- **GC (sieve 1513x).** `Repr::Cons(Box<(Term, Term)>)` makes every cons
  cell an independent `Box::new`/`free`; GC root materialization
  *deep-clones* list spines; the liveness check is structural
  `Hash`/`Eq` over the spine (O(K)) instead of O(1) pointer identity.
  All of it stems from terms being scattered individual boxes rather
  than living on a contiguous arena (list/GC doc, ranks 1-3).
- **Memory (248 kB/proc).** The 56-byte `Term` is ~7x OTP's 8-byte
  `Eterm`. That 7x multiplies *every* per-process term store: the
  1024-slot X-register file (57 kB), the 233-slot young heap floor
  (13 kB), mailbox, pdict, literal operands (memory doc, ranks 1-3).

**The deep fix is one change: a tagged-immediate / NaN-boxed narrow
`Term`** (target ~8-16 bytes; small `Int`/`Atom`/`Nil`/`Pid`/`Port`
immediate, no box, no drop glue). It shrinks the X-reg file ~3.5x,
shrinks the heap floor ~3.5x, makes small-int clone a register move
(killing the dispatch data-movement tax), and -- paired with an arena
for the boxed variants -- lets cons cells bump-allocate and lets GC use
pointer identity. **It is also the single highest-risk change in the
program:** it touches the foundation type every crate depends on, needs
its own ADR, and demands a full differential-oracle pass (ADR 0008).

The strategic consequence, stated by the dispatch doc's conclusion and
adopted here: **the localized, low-risk wins recover a large fraction of
the 125x BEFORE the term-representation surgery.** We bank those first
(they are independently valuable, independently revertable, and de-risk
the deep change by isolating how much of each gap is data-movement vs.
representation). The deep TIER-C swings come last, on a foundation that
already proved where the cost lives.

---

## 2. Unified, dependency-ordered chunk list

Risk tiers:

- **TIER-A (low-risk-localized):** mechanical, no observable behaviour
  change. The differential oracle stays green by construction (same
  result terms, same reduction accounting). Do first.
- **TIER-B (behaviour-change-needs-oracle):** changes GC/heap *timing*
  or trigger. MUST be guarded by the GC reduction-count differential
  oracle (ADR 0008) so DREAM's reduction accounting and
  `process_info(heap_size)` do not diverge from C BEAM. Oracle
  requirement noted per chunk.
- **TIER-C (deep-substrate):** own ADRs, full differential passes,
  largest swings. Do last / carefully.

Each row: ID, what, source doc, crate(s), tier, parallelizability,
deps. "serializes-interp" means it edits `dreamvm-interp` and therefore
cannot run concurrently with any other interp-touching chunk.

### TIER-A -- localized wins (do first)

| ID | Chunk | Source | Crate(s) | Parallelizable? | Deps |
|----|-------|--------|----------|-----------------|------|
| A1 | Drop the per-instruction `cur_module` `Arc::clone` (kills ~12 atomic RMW/call); reshape the `dispatch_instr` borrow | dispatch rank 2 / seq 1 | `dreamvm-interp` | **serializes-interp** | none |
| A2 | Inline small-`Int` `+`/`-`/`*`/comparison in `op_gc_bif1/2`; demote the two release `assert!` to `debug_assert!` | dispatch rank 3 / seq 2 | `dreamvm-interp` (+ read-only on `dreamvm-bif-erlang`) | **serializes-interp** | none |
| A3 | Pre-resolve `Call`/`CallOnly`/`SelectVal` labels to offsets at load; drop the SipHash `HashMap` lookup (or swap to `Vec<usize>`/`FxHashMap`) | dispatch rank 4 / seq 3 | `dreamvm-ir` (lower) + `dreamvm-interp` (resolve_label sites) | **serializes-interp** (interp half) | none |
| A4 | `Task.module: DreamModule` -> `Arc<DreamModule>`; stop the per-spawn deep clone | memory rank 4 / seq 1 | `dreamvm-sched` | parallel (sched-only) | none |
| A5 | bit-binary **Chunk 1**: add `Repr::BitBinary` + `BitBinary` struct + canonical `Term::bitstring` constructor (eager byte-aligned demotion); `Eq`/`Ord`/`Hash`/`Display`. No interp wiring, no behaviour change. | bit-binary chunk 1 | `dreamvm-term` | parallel (term-only) | none |

### TIER-B -- behaviour/timing change, oracle-guarded

| ID | Chunk | Source | Crate(s) | Parallelizable? | Deps |
|----|-------|--------|----------|-----------------|------|
| B1 | Allocation-pressure GC trigger (K3): fire GC from `test_heap`/`allocate` on heap-short, not every slot boundary | list/GC target B | `dreamvm-gc` + `dreamvm-sched` + `dreamvm-interp` (test_heap/allocate arms) | **serializes-interp** (interp arm) | none; lands with GC reduction-charging |
| B2 | Young-heap grow-on-demand: start the young `Vec` at `Vec::new()`, grow toward the 233 limit; GC still gates at `young_limit=233` | memory rank 3 / seq 3 | `dreamvm-gc` | parallel (gc-only) | none |
| B3 | X-register GC-root narrowing: tighten the `None`-fallback of `gc_x_root_extent` so a missing live hint does not scan all 1024 x_regs | list/GC target D | `dreamvm-sched` (+ `dreamvm-interp` hint) | **serializes-interp** if it touches the hint | none |

**Oracle requirement for every TIER-B chunk:** the GC
reduction-count differential oracle (ADR 0008) must show DREAM's
per-workload reduction count and `process_info(heap_size)` track C BEAM
across the change. B1 changes *when* GC fires; B2/B3 change *how much*
is scanned/allocated. None may change *which* terms survive -- that is
the regression bar. B1 in particular must land *with* GC
reduction-cost charging so the oracle can validate end-to-end (the
list/GC doc and the K3 cluster make this coupling explicit). If the
reduction-count oracle does not yet exist, building it is the gating
sub-task for the TIER-B wave.

### TIER-C -- deep substrate (do last, own ADRs)

| ID | Chunk | Source | Crate(s) | Parallelizable? | Deps | ADR |
|----|-------|--------|----------|-----------------|------|-----|
| C1 | **NaN-boxed / narrow `Term`** (~8-16 B; immediate small `Int`/`Atom`/`Nil`/`Pid`/`Port`; shed manual `Drop` for immediates) | dispatch rank 1 / memory rank 2 | `dreamvm-term` (then *every* dependent) | **single-file, whole-VM** | de-risked by A1-A3; subsumes B2's heap-floor win | **new ADR** |
| C2 | Cheaper register file: inline/fixed-size x_regs array + bounds-check elision on loader-validated bytecode | dispatch rank 5 / seq 5 | `dreamvm-interp` | **serializes-interp** | best after C1 (clone half of the cost vanishes) | -- |
| C3 | X-register file off-process: per-scheduler scratchpad + live-spill on park (mirrors `ErtsSchedulerRegisters`) | memory rank 1 / seq 2 | `dreamvm-interp` + `dreamvm-sched` | **serializes-interp** | needs the `live`-hint discipline (already wired); changes storage, not observable semantics | **new ADR if it changes observable park/resume semantics** |
| C4 | Arena / bump-allocate cons cells (`Repr::Cons` over a slab); reference-based GC roots; pointer-identity (or generation-stamp) liveness | list/GC targets A + C | `dreamvm-term` + `dreamvm-gc` + `dreamvm-interp` + `dreamvm-sched` | **single-file, multi-crate** | wants C1 settled (term shape) first; the GC-root rework (target C) lands *inside* this | **ADR 0009 unsafe gate** (criterion >=20% evidence) |
| C5 | Dispatch flattening (fold hot `op_*` inline, precompute per-instruction cost, consider direct-threading) | dispatch rank 6 / seq 6 | `dreamvm-interp` | **serializes-interp** | ceiling work; do only after C1 proves data-movement was the bulk | -- |
| C6 | Multi-scheduler `Environment`-sharing, chunks 1-8 (BifDispatch -> scalars -> ETS RwLock -> code locks -> module snapshot -> ControllerSet -> ProcessBifCtx Arc reshape -> `Arc<Environment>`+SchedulerId) | scheduler-decomp chunks 1-8 | `dreamvm-sched` (chunk 7-8 touch the per-slot ctx in `run_loop`) | **mostly sched-internal, serial within sched**; chunks are sequential by construction | self-contained 8-chunk series; prerequisite for the *multi-scheduler runtime* (ring/spawn throughput) | (no new ADR; follows existing decomposition design) |
| C7 | bit-binary **Chunks 2-5**: match-side bit views; construct-side bit results; type-test/size BIFs; `Repr::Binary` consumer audit | bit-binary chunks 2-5 | `dreamvm-term` + `dreamvm-interp` (`dispatch/binary.rs`) + `dreamvm-bif-erlang` | **serializes-interp** (binary.rs) | A5 (the repr) | (no new ADR) |
| C8 | bit-binary **Chunk 6** (follow-on): zero-copy send / refc-binary (`Repr::Binary` carries an `Arc<[u8]>` slice) | bit-binary chunk 6 | `dreamvm-term` (+ send path) | parallel-ish | C7 | **ADR 0009 unsafe-adjacent / perf gate** (criterion on the broadcast workload) |

Note on C6 placement: the scheduler-environment decomposition is a
*correctness-preserving, single-scheduler-identical* 8-chunk series
(every chunk but the last keeps one scheduler; uncontended locks change
no behaviour). It does **not** itself improve fib/sieve/memory -- it is
the **prerequisite** for the multi-scheduler runtime that closes
**ring 98x** and the **spawn-throughput / gen_server** gaps (the
ring/spawn perf bar is multi-core-bound, not single-stream-bound). It is
listed in TIER-C because it is deep and load-bearing, but it is
**independent of C1/C4** (it touches `dreamvm-sched`'s `Environment`,
not `Term`), so it can run *in parallel with* the term/GC surgery -- see
the parallelizability map.

---

## 3. Parallelizability map

The orchestration-critical constraint: **most dispatch and GC wins live
in `dreamvm-interp`, and concurrent edits to `dreamvm-interp` conflict.**
Any two chunks that both touch `dreamvm-interp` MUST serialize through a
single agent / single branch. The chunks that touch *disjoint* crates
can run 4-wide.

Crate-touch summary:

| Chunk | term | ir | interp | gc | sched | bif-erlang |
|-------|:----:|:--:|:------:|:--:|:-----:|:----------:|
| A1 | | | X | | | |
| A2 | | | X | | | (read) |
| A3 | | X | X | | | |
| A4 | | | | | X | |
| A5 | X | | | | | |
| B1 | | | X | X | X | |
| B2 | | | | X | | |
| B3 | | | (X) | | X | |
| C1 | X | | (all) | (all) | (all) | (all) |
| C2 | | | X | | | |
| C3 | | | X | | X | |
| C4 | X | | X | X | X | |
| C6 | | | | | X | |
| C7 | X | | X | | | X |

**Verdict -- what serializes through interp vs. what runs 4-wide:**

- **Serialize through `dreamvm-interp` (single-file lane):** A1, A2, A3
  (interp half), B1 (interp arm), B3 (if it touches the hint), C2, C3,
  C4, C5, C7. These cannot be dispatched concurrently with each other.
  This is the long pole of the whole program; the interp lane is the
  scheduling bottleneck.
- **Run 4-wide (crate-disjoint, no interp):** A4 (sched), A5 (term), B2
  (gc), and the **entire C6 scheduler-environment series** (sched). C6
  is the big parallel opportunity: it never touches `Term` or the
  interp dispatch loop, so it can proceed on its own branch *alongside*
  the interp/term lane for the duration of the program.

### Proposed waves (each wave = crate-disjoint chunks that run in parallel)

- **Wave 1 (TIER-A, 3 lanes):**
  - Lane 1 (interp, serial): **A1 -> A2 -> A3** (one agent, in order).
  - Lane 2 (sched): **A4**.
  - Lane 3 (term): **A5**.
  - C6 chunks 1-2 (sched) may also start here on a fourth lane if agent
    budget allows -- they are sched-internal and conflict only with A4,
    so sequence A4 then C6-ch1 on the same sched lane, or run C6 on its
    own branch and rebase.
- **Wave 2 (TIER-B, oracle-guarded, 2 lanes):**
  - Lane 1 (interp+gc+sched, serial): **B1** (needs the reduction-count
    oracle; build it as the gating sub-task), then **B3**.
  - Lane 2 (gc): **B2**.
  - C6 continues on its own lane.
- **Wave 3 (TIER-C term surgery, mostly single-file):**
  - **C1** (NaN-boxed `Term`) -- whole-VM, single-file, its own ADR and
    differential pass. Everything in the interp lane pauses for it.
  - C6 continues *in parallel* (disjoint crate).
  - bit-binary **C7** can run after A5 on the term/interp lane, but must
    not overlap C1 (both touch `Term`); sequence C7 *after* C1 or
    *before* C1 starts, not during.
- **Wave 4 (TIER-C arena + register + ceiling):**
  - **C2 -> C4 -> C3 -> C5** on the interp lane, in that order (C4 is the
    arena, the big one; C2 register-file cleanup before it; C3 off-proc
    after; C5 dispatch flattening last as ceiling work).
  - C6 lands its final chunk (the `Arc<Environment>` flip) whenever its
    series completes -- independent of this wave.
- **Wave 5 (perf follow-ons):** C8 (zero-copy send) after C7; the
  **multi-scheduler runtime** (cross-scheduler send H4, port migration
  H6, shared halt H7, work-stealing) after C6 -- this is the wave that
  actually closes **ring 98x** and the spawn/gen_server throughput gaps.

---

## 4. Recommended wave sequence + rationale

1. **Wave 1 first, always.** The dispatch doc's measured conclusion is
   explicit: the 125x is *dominated by data movement* (Int clones
   through a boxed term, per-instruction atomic refcount churn,
   double-clone through the BIF slice), not by dispatch shape. A1-A3 are
   localized, no-semantic-change, individually-revertable, and recover a
   large fraction of fib's 125x **before any term surgery**. A4 (shared
   `Arc<DreamModule>`) is a pure memory win that aligns with OTP's
   shared-code model and is the lowest-risk reduction. A5 stages the
   bit-binary repr with zero behaviour change. Banking Wave 1 also
   *de-risks C1*: it tells us how much of each gap survives the cheap
   fixes, so we enter the term-representation surgery knowing the true
   remaining payoff.

2. **Wave 2 (TIER-B) next, gated on the oracle.** B1/B2/B3 change GC and
   heap timing. They are low *correctness* risk but they move reduction
   accounting, so they cannot land until the GC reduction-count
   differential oracle can prove DREAM still tracks C BEAM. Building that
   oracle is the gating sub-task; it also pays forward into C1/C4
   validation. B1 (allocation-pressure trigger) is the highest-leverage
   TIER-B item for sieve (fewer GC fires -> proportionally less
   root-clone + structural-hash exposure even before the arena exists).

3. **Wave 3: the deep term change (C1) only after Waves 1-2.** This is
   the single highest-risk, highest-payoff change. It compounds across
   dispatch + GC + memory at once. It gets its own ADR and a full
   differential pass. It is single-file by necessity (it touches the
   foundation type), which is why the cheap interp-lane wins (A1-A3, C2
   is deferred to after it) are banked first -- so the interp lane is
   not blocked on C1 while easy wins sit unclaimed. The scheduler series
   (C6) runs *in parallel* throughout, because it is crate-disjoint.

4. **Wave 4: arena + register cleanup.** With the narrow `Term` settled,
   C4 (arena/bump-alloc cons + reference-based GC roots + pointer
   liveness) collapses sieve's ranks 1-3+5 together; it is the ADR-0009
   unsafe-gated structural fix and the dominant sieve win. C2 (register
   file) precedes it as cleanup; C3 (X-reg off-process) and C5 (dispatch
   flattening / ceiling work) follow. These are sequenced last because
   each is a large swing that wants the foundation stable first.

5. **Wave 5: throughput follow-ons.** C8 (zero-copy send) and, crucially,
   the **multi-scheduler runtime** built on C6's shared `Environment`.
   The single-stream work (Waves 1-4) closes fib/sieve/memory; only
   multi-core execution closes **ring 98x** and the spawn/gen_server
   throughput bar, which are multi-scheduler-bound, not dispatch-bound.

Throughout: the **C6 scheduler-environment series runs as its own
parallel lane** from Wave 1 onward. It is the longest crate-disjoint
chain available and the prerequisite for the throughput wave, so
starting it early maximizes overlap with the serial interp lane.

---

## 5. Changes needing a fresh ADR before implementation

Three items must not start implementation until an ADR is accepted:

1. **NaN-boxed / narrow `Term` (C1).** Changes the foundation type's
   in-memory encoding (target ~8-16 B; immediate small
   `Int`/`Atom`/`Nil`/`Pid`/`Port`; sheds manual `Drop` for immediates).
   It is *additive-safe* (observable term semantics -- ordering,
   equality, printing -- are preserved by the encode/decode layer), but
   the surface is the whole VM and the risk is maximal. Needs its own
   ADR plus a full ADR-0008 differential-oracle pass. **(dispatch rank
   1, memory rank 2.)**

2. **Arena / bump-allocated cons cells (C4).** Replacing
   `Repr::Cons(Box<...>)` with arena-backed cells and raw pointers
   engages **ADR 0009** (unsafe behind a per-crate Cargo feature gate,
   default off, with criterion evidence of >=20% on a realistic
   workload). The arena, the reference-based GC root interface, and the
   pointer-identity/generation-stamp liveness check all land together
   under that gate. **(list/GC targets A + C.)**

3. **X-register file off-process (C3) -- ADR only if it changes
   observable park/resume semantics.** The per-scheduler scratchpad +
   live-spill is presented as a pure storage relocation that is *more*
   OTP-faithful (it mirrors `ErtsSchedulerRegisters`), so if registers
   are restored byte-identically before each slot resumes it needs no
   ADR. Flag it for an ADR check: if the spill/restore alters any
   observable park/resume timing, `process_info`, or introspection
   surface, it crosses into ADR territory. Resolve at design time.
   **(memory rank 1.)**

C8 (zero-copy send) is a perf follow-on gated like any perf work
(criterion on the Phoenix broadcast workload, ADR-0009-adjacent); it is
behaviour-neutral so it does not need a *fresh decision* ADR, only the
benchmark gate. The C6 scheduler-environment series follows the existing
`scheduler-environment-decomposition.md` design and needs no new ADR.

---

## 6. One-screen orchestration summary

- **Dispatch first, surgery last.** A1-A3 (interp, serial) + A4 (sched)
  + A5 (term) recover most of fib's 125x with zero behaviour change.
- **Interp is the long pole.** A1, A2, A3, B1, B3, C2, C3, C4, C5, C7
  all serialize through `dreamvm-interp`. A4, A5, B2, and the **whole C6
  scheduler series** run crate-disjoint and parallel.
- **Two ADRs are mandatory** before code: NaN-boxed `Term` (C1) and the
  ADR-0009 unsafe arena (C4). X-reg off-process (C3) is an ADR
  *maybe* (only if park/resume semantics shift).
- **TIER-B needs the GC reduction-count oracle built first** so B1/B2/B3
  cannot drift DREAM's reduction accounting from C BEAM.
- **Single-stream work closes fib/sieve/memory; the multi-scheduler
  runtime (built on C6) closes ring 98x and spawn/gen_server throughput.**
  Start C6 early on its parallel lane.
