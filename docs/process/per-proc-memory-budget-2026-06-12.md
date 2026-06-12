# Per-process memory floor: byte-budget -- 2026-06-12

Follow-on to `docs/process/perf-spawn-rss-2026-06-12.md`, which measured
DREAM's per-idle-process resident floor at **248 kB/proc vs C BEAM
2.4 kB (~103x)** and attributed only ~32 kB to the X-register file,
leaving ~216 kB unexplained. This document accounts for the 248 kB
against the actual data structures, names the dominant divergences from
OTP with file:line cites, and ranks the reducible components.

Every DREAM size below is from `std::mem::size_of` / `Vec::capacity`
measured against the live `dreamvm-cli` release binary at HEAD (a
temporary measurement test + a trace probe in the spawn-park path; both
reverted before commit). Every OTP claim is cited to
`~/github/erlang/otp/erts/emulator/beam/`. No fabricated numbers.

## Headline correction to the prior estimate

The prior doc's "~32 kB X-register file" used a 32-byte `Term`. The
real `Term` is **56 bytes** (`size_of::<dreamvm_term::Term>() == 56`;
`Repr` is a wide enum -- `BigInt`, `Vec<Term>`, `imbl::HashMap`,
`Box<...>` variants set the size). So the X-register file is
**1024 * 56 = 57,344 bytes**, not 32 kB. The prior 32 kB figure
understated the single largest component by ~25 kB.

## Where the per-process state lives

Two structs hold per-process state; a parked idle worker owns one of
each plus a per-worker module clone:

- `dreamvm_interp::ProcessImpl<P>` -- the execution PCB (registers,
  stacks, IP). `crates/dreamvm-interp/src/lib.rs:1218`.
- `dreamvm_process::Process` -- the lifecycle PCB (heap, mailbox,
  links, monitors, signal queue). `crates/dreamvm-process/src/process.rs:959`.
- `Task<P>` wraps `ProcessImpl` **plus a by-value `DreamModule`**
  (`module: DreamModule`, not `Arc<DreamModule>`):
  `crates/dreamvm-sched/src/task.rs:54,57`. A parked worker's `Task`
  lives in `Pool::tasks: HashMap<ErlPid, Task<P>>`
  (`crates/dreamvm-sched/src/pool.rs:54`); its `Process` lives in the
  `ProcessTable`.

The spawn path deep-clones the whole module per process:
`crates/dreamvm-sched/src/run_loop/drain.rs:1232` builds the Task with
`(*module).clone()`, and `Scheduler::spawn` takes `DreamModule` by value
(`crates/dreamvm-sched/src/run_loop/mod.rs:60`). Live trace on a parked
`spawn_idle:idle_worker/0` worker confirmed each one holds its own copy:
`x_regs.cap=1024`, `module.instructions.cap=68`,
`y_stack/call_stack/pdict/fr_regs.cap=0`.

## Measured struct sizes (HEAD, x86_64)

| Type | `size_of` (bytes) |
|------|-------------------|
| `Term` | 56 |
| `Instruction` | 192 |
| `Process` (lifecycle PCB) | 1136 |
| `ProcessImpl<LatencyPolicy>` | 504 |
| `ProcessHeap` | 72 |
| `FunctionIr` | 32 |
| `DreamModule` | 272 |
| `Task<LatencyPolicy>` | 840 |

## Eager per-process heap allocations at spawn

These allocate at `Process::new` / `ProcessImpl::new` / module clone and
stay resident for the parked worker's whole life:

| Allocation | Where | Eager? | Bytes (requested) |
|-----------|-------|--------|-------------------|
| X-register file: `Vec<Term>` cap 1024 | `ProcessImpl::new` -> `(0..X_REG_COUNT).map(...).collect()`, `crates/dreamvm-interp/src/lib.rs:4513`; `X_REG_COUNT=1024` `:4504` | **eager** | **57,344** |
| Young heap: `Vec<Term>` cap 233 | `ProcessHeap::new`/`with_capacity` -> `Vec::with_capacity(233)`, `crates/dreamvm-gc/src/heap.rs:189`; `INITIAL_HEAP_SIZE=233` `:72` | **eager** | **13,048** |
| Module-instr clone: `Vec<Instruction>` cap 68 | per-proc `(*module).clone()` for `spawn_idle`, `crates/dreamvm-sched/src/run_loop/drain.rs:1232` | **eager** | **13,056** |
| `Process` struct (in `ProcessTable`) | `crates/dreamvm-process/src/process.rs:959` | eager | 1,136 |
| `Task` minus its Vec heaps (inline ProcessImpl 504 + DreamModule 272 + frame) | `crates/dreamvm-sched/src/task.rs:44` | eager | ~840 |
| Module `functions` clone: `Vec<FunctionIr>` cap 8 | module clone | eager | 256 |
| Module `label_offsets` clone: `HashMap` 15 entries | module clone | eager | ~640 |
| **Directly-attributable subtotal** | | | **~86 kB** |

Old generation is **not** preallocated. The prior backlog note ("old-gen
starts at 2*INITIAL_HEAP_SIZE = 466 slots") is **wrong**: `old: Vec::new()`
starts at capacity 0 (`crates/dreamvm-gc/src/heap.rs:190`). `old_limit`
(466) is a growth *threshold*, not a preallocation. Remove that note.

Lazy (cap 0 at spawn, confirmed on a parked worker): `y_stack`,
`call_stack`, `catch_stack`, `pdict`, `fr_regs`, `pending_apply_fun`
(`ProcessImpl`); `mailbox` `VecDeque`, `signal_queue`, `links` `BTreeSet`,
`links_unlinking`/`monitors_in`/`monitors_out`/`io_opts`/`io_reply_waiters`
`HashMap`s, `last_calls`/`mailbox_tokens` `VecDeque`s (`Process`). These
match OTP's lazy posture and cost nothing for an idle worker.

## Reconciling ~86 kB requested vs 248 kB resident

The directly-attributable data is ~86 kB/proc, but the measured resident
marginal is **248 kB/proc** (linear and stable across N=1000/2000/4000:
262,152 / 510,812 / 1,009,360 kB over a 13,648 kB baseline = 248 kB/proc
each). The ~160 kB gap is allocator-level, not a hidden data structure:

- **It is genuinely held, not a transient peak.** `VmRSS == VmHWM` and
  both stay flat at 1,009,652 kB for the whole sleep window at N=4000.
- **It is glibc brk-heap, not mmap or thread arenas.** `/proc/pid/smaps`
  shows ~982 MB of the ~1009 MB in a single `[heap]` (brk) segment;
  `MALLOC_ARENA_MAX=1|2` changes nothing (single-threaded `dream run`,
  `Threads: 1`).
- **It is ~90% live/page-rounded, ~10% fragmentation.** `LD_PRELOAD`
  jemalloc -> 233 kB/proc, tcmalloc -> 228 kB/proc (vs glibc 248). A
  better allocator recovers only 6-8%, so this is not classic
  free-list fragmentation -- it is the page-resident cost of many
  whole-page-rounded per-worker blocks (each parked worker's 57 kB
  x_regs + 13 kB heap + 13 kB instrs land on ~22 distinct 4 kB pages
  that never pack with another worker's blocks) plus the churn of the
  recursive `spawn_n/1` coordinator building a 4000-cons list and 4000
  body-recursive frames while interleaving 4000 spawns, all faulted into
  the high-water brk that never shrinks.

The actionable conclusion does not depend on splitting the last ~160 kB
to the byte: **shrinking the eager per-worker data shrinks both the data
itself and its page-rounding/churn multiplier.** The 57 kB x_reg file is
the dominant lever -- it is the largest single block and the one OTP does
not pay per-process at all.

## C BEAM comparison (why OTP is 2.4 kB/idle-proc)

The decisive structural difference: **OTP does not store the X-register
file on the process.** It lives once per scheduler thread:

- `ErtsSchedulerRegisters.x_reg_array` holds `ERTS_X_REGS_ALLOCATED`
  (`MAX_REG+3 = 1027`) `Eterm` slots, and is a field of
  `ErtsSchedulerData.registers` -- **per scheduler, not per process**.
  `erl_process.h:626,660-662,688`; `MAX_REG 1024` / `ERTS_X_REGS_ALLOCATED
  (MAX_REG+3)` at `erl_vm.h:55,64`. Access in BIFs is
  `erts_proc_sched_data(Proc)->registers->x_reg_array.d` (`bif.h:244`).
- A parked OTP process holds only `def_arg_reg[6]` (6 inline argument
  words) + an `arg_reg` pointer -- `erl_process.h:1076-1079`. So OTP's
  per-process register cost is ~48 bytes, vs DREAM's **57,344 bytes**.

Heap: OTP allocates `sz = max(arg_size + S_RESERVED, min_heap_size)`
words once at spawn (`erl_process.c:12550,12587-12593`), with
`min_heap_size = H_MIN_SIZE = H_DEFAULT_SIZE = 233` words
(`erl_vm.h:66`). At 8 bytes/word that is ~1.86 kB. DREAM allocates the
same 233 *slots* but at 56 bytes/slot = **13 kB** -- a 7x heap-floor
inflation driven entirely by the wide `Term`.

PCB: OTP's `Process` struct is a few hundred bytes of tightly-packed
fields (`erl_process.h:~1040-1470`); DREAM's `Process` (1136) +
`ProcessImpl` (504) are comparable in spirit but carry the per-proc
module clone alongside.

So OTP's ~2.4 kB/idle-proc = ~1.86 kB heap floor + a few hundred bytes
PCB + 0 bytes of X-registers + lazy everything-else. DREAM pays 57 kB of
X-registers and a 7x-wider heap floor *per process*, then multiplies it
by page-rounding and brk churn.

## Ranked reduction targets

### 1. X-register file: 57 kB eager -> per-scheduler scratchpad (or live-narrowed)

`x_regs: Vec<Term>` cap 1024, faulted to 1024 Nils at spawn,
`crates/dreamvm-interp/src/lib.rs:4513`. **Dominant component; the one OTP
charges zero per process.**

- **OTP-faithful fix (largest win):** move the X-register file off
  `ProcessImpl` and onto a per-scheduler scratchpad, mirroring
  `ErtsSchedulerRegisters` (`erl_process.h:626/688`). Registers are live
  only *during* a slot; a parked process needs none of them. On park,
  spill only the live X-registers (bounded by the BEAM `live` operand DREAM
  already tracks -- `record_gc_live`/`take_gc_live_hint`,
  `crates/dreamvm-interp/src/lib.rs:4549,4563`) into a right-sized
  `Vec`; on resume, lay them back into the shared scratchpad. An idle
  worker parked in `receive` has 0 live X-registers, so it holds 0 bytes.
  **Est. saving: ~57 kB/proc** (down to ~0 for idle workers), the single
  biggest lever.
- **Cheaper interim fix:** keep per-process storage but allocate
  `Vec::new()` and grow on demand (a fresh worker uses x0..x2 for the
  spawn args, then parks). **Est. saving: ~56 kB/proc** for idle workers,
  with a regrow cost on the first busy slot.
- **BEAM-compat risk:** none if registers are restored byte-identically
  before each slot resumes. This is purely a storage relocation; observable
  semantics (register contents during execution) are unchanged. The
  per-scheduler scratchpad is exactly OTP's design, so it is *more*
  faithful, not less. The live-spill must use the same `live` discipline
  as the GC root scan (already correct) so no live value is dropped.

### 2. `Term` width: 56 bytes -> tagged/narrow representation

`Term`/`Repr` at `crates/dreamvm-term/src/term.rs:358,650`. 56 bytes is
~7x OTP's 8-byte `Eterm`. This multiplies *every* per-proc term store:
x_regs (item 1), the heap floor (item 3), the module-instr `Literal`
operands, the mailbox, the pdict. Shrinking `Term` is the highest-
leverage change but also the deepest (touches the whole VM).

- **Fix:** NaN-boxing / tagged-pointer `Term` (the prior doc's
  "X-reg-scale" item). Target ~8-16 bytes. **Est. saving compounds across
  every other item:** at 16 B/Term the x_reg file is 16 kB (not 57),
  the heap floor is 3.7 kB (not 13), etc.
- **BEAM-compat risk:** large surface but *additive-safe* -- it is an
  internal encoding change; observable term semantics (ordering, equality,
  printing) must be preserved by the encode/decode layer. This is the
  riskiest item and wants its own ADR + differential-oracle pass. It is
  the necessary deep fix once item 1 is banked.

### 3. Young heap floor: 233 slots * 56 B = 13 kB -> word-faithful

`ProcessHeap::with_capacity(233)` -> `Vec::with_capacity(233)`,
`crates/dreamvm-gc/src/heap.rs:189`; `INITIAL_HEAP_SIZE=233` `:72`. The
*slot count* (233) is OTP-faithful (`H_DEFAULT_SIZE`, `erl_vm.h:66`); the
*byte size* is 7x OTP because the slot is a 56-byte `Term` not an 8-byte
word. Mostly subsumed by item 2 (narrow Term). Standalone option: start
the young `Vec` at `Vec::new()` and grow toward the 233 limit on demand
(OTP allocates `H_DEFAULT_SIZE` words up front, so growing-on-demand is a
*divergence* from OTP's eager allocation, but observationally identical
for valid bytecode -- the limit still gates GC at 233). **Est. saving:
~13 kB/proc for an idle worker that never allocates.**
- **BEAM-compat risk:** none observable. `young_full()` still triggers at
  `young_limit=233` regardless of current `Vec` capacity; GC timing and
  `process_info(heap_size)` are driven by the limit/`HEAP_SIZES` table,
  not the `Vec`'s backing capacity.

### 4. Per-process module clone: 13 kB+ eager -> shared `Arc<DreamModule>`

`Task.module: DreamModule` by value (`crates/dreamvm-sched/src/task.rs:57`),
deep-cloned per spawn at `crates/dreamvm-sched/src/run_loop/drain.rs:1232`
and `crates/dreamvm-sched/src/run_loop/mod.rs:60`. Every process running
the same module holds an independent copy of its entire instruction stream
+ function table + label map. For `spawn_idle` that is ~13 kB; for a real
OTP module (gen_server, supervisor, a Phoenix controller) it is far larger
and scales with module size, not process count -- 10k gen_servers would
each clone the full `gen_server` bytecode.

- **Fix:** store `Arc<DreamModule>` in `Task` instead of a by-value clone.
  The scheduler already holds modules as `Arc<DreamModule>` in
  `env.modules` (`crates/dreamvm-sched/src/run_loop/drain.rs:1172-1173`
  does `Arc::clone(m)`); the by-value `(*module).clone()` at the Task
  boundary throws that sharing away. Switching `Task.module` to
  `Arc<DreamModule>` makes the per-proc cost O(1) refcount bump instead of
  O(module-size) deep copy. OTP shares code globally (absolute code
  pointers into one loaded image); `Arc<DreamModule>` is the faithful
  analog. **Est. saving: ~13 kB/proc for `spawn_idle`; proportional to
  module size for real workloads (often the largest win after x_regs for
  fat modules).**
- **BEAM-compat risk:** none. The module is immutable after load; sharing
  it read-only across processes is exactly OTP's model. The hot-reload
  path already keys generations via the `Arc` in `env.modules` and the
  per-process `pinned_code_gen` (`crates/dreamvm-process/src/process.rs:1172`),
  so a shared `Arc` does not change reload semantics -- it aligns with them.

## Ordered reduction sequence

1. **`Task.module` -> `Arc<DreamModule>`** (item 4). Lowest risk, no Term
   surgery, no register relocation; immediately removes the per-proc module
   clone (~13 kB for `spawn_idle`, much more for real modules) and is a
   pure win that aligns with OTP's shared-code model. Re-run
   `scripts/perf-spawn-rss.sh` to confirm the marginal drop.
2. **X-register file off-process** (item 1, per-scheduler scratchpad +
   live-spill on park). Largest single per-proc win (~57 kB) and OTP-
   faithful. Medium risk: needs the spill/restore to honour the existing
   `live` discipline.
3. **Young-heap grow-on-demand** (item 3). ~13 kB for idle workers; small,
   self-contained, no observable change.
4. **Narrow `Term`** (item 2). Deepest change, own ADR + differential
   pass; compounds the savings of items 1 and 3 (x_reg file and heap floor
   both shrink ~3.5x further). Land last, behind its own soak.

After items 1-3, an idle worker's directly-attributable eager data drops
from ~86 kB to roughly: ~0 x_regs + ~0 young + ~0 module-clone + ~1.6 kB
PCB structs + small lazy-stays-lazy = **low single-digit kB**, before the
allocator multiplier -- which itself shrinks because there are far fewer
whole-page blocks per worker to round up. Item 4 then narrows the
remaining term-bearing structures toward OTP's 8-byte-word floor.

## Validation against the live VM

`scripts/perf-spawn-rss.sh` (and direct `/proc/<pid>/status VmHWM` reads
on `dream run .../spawn_idle.beam spawn_idle:run/2 N MS`) at HEAD:

```
N       | DREAM VmHWM kB | per-proc marginal (over 13,648 kB baseline)
--------+----------------+---------------------------------------------
1000    |         262152 |  248 kB/proc
2000    |         510812 |  248 kB/proc
4000    |        1009360 |  248 kB/proc   (linear -> genuinely per-worker)
```

Allocator cross-check (N=2000, baseline-subtracted): glibc 248,
jemalloc 233, tcmalloc 228 kB/proc -> the gap above the ~86 kB of
attributable data is ~90% page-rounded-live, ~10% allocator
fragmentation. The reduction targets attack the ~86 kB of live data; the
page-rounding/churn multiplier shrinks with it.
