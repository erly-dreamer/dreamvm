# Interpreter dispatch-loop cost analysis -- fib 125x (2026-06-12)

## Scope and method

The v0.6 perf oracle (`scripts/perf-throughput.sh`) reports DREAM's
interpreter at **~125x slower than C BEAM on `fib`** -- naive
doubly-recursive Fibonacci, no bignum, no lists, no spawn. That isolates
the *control-flow / dispatch* cost: function call/return, opcode
dispatch, operand/register handling, frame setup/teardown. `factorial`
(0.68x, i.e. faster than C BEAM) is bignum-bound and tells us nothing
about dispatch, so it is excluded.

This doc explains where the 125x goes and names concrete,
code-located optimization targets for the single-stream dispatch-loop
work that follows.

Method (no perf/valgrind/flamegraph in this environment):

1. **Static read** of the dispatch loop, opcode handlers, term
   representation, and BIF dispatch path
   (`crates/dreamvm-interp/src/lib.rs`,
   `crates/dreamvm-term/src/term.rs`,
   `crates/dreamvm-bif-erlang/src/{dispatch,arith}.rs`,
   `crates/dreamvm-bif-macro/src/lib.rs`).
2. **BEAM disassembly** of `fib.erl` via `erlc -S` to count the exact
   opcode sequence per recursive call.
3. **Measured counters** -- temporary `AtomicU64` instrumentation on
   `Term::clone`, the per-instruction `Arc::clone`, and the call-frame
   `Arc::clone`, driven by `fib:fib(25)` through the real `Vm`. (All
   instrumentation reverted; only this doc is committed.)
4. **Criterion baseline** -- `cargo bench -p dreamvm --bench fib`.
5. **C BEAM comparison** against `~/github/erlang/otp/erts/emulator/beam/`.

## Measured baselines

Criterion (`benches/fib.rs`, release, this worktree's disk target):

| size  | result   | wall time | recursive calls (approx) |
|-------|----------|-----------|--------------------------|
| n25   | 75025    | 47.4 ms   | ~0.24 M                  |
| n30   | 832040   | 524 ms    | ~2.7 M                   |
| n35   | 9227465  | 5.90 s    | ~29 M                    |

`fib(N)` performs `2*fib(N+1)-1` total clause entries; the non-leaf
(recursive) clause is entered `fib(N+1)-1` times.

Instrumented `fib(25)` (242,784 non-leaf calls):

| counter                         | total     | per non-leaf call |
|---------------------------------|-----------|-------------------|
| instructions dispatched         | 2,670,628 | **11.0**          |
| `Term::clone` calls             | 2,549,261 | **10.5**          |
| ...of which clone an `Int`      | 2,549,261 | **10.5** (100%)   |
| `Arc::clone(cur_module)` (loop) | 2,670,628 | **11.0**          |
| `Arc::clone(cur_module)` (frame)| 242,784   | **1.0**           |

Headline: **every term clone in fib is an `Int` clone** -- there is no
list, tuple, or heap structure in the workload, so 100% of the 10.5
clones/call are small-integer copies that should be trivially cheap but
are routed through `Term`'s newtype + manual-`Drop` machinery. And the
loop does **one atomic refcount bump per instruction** (11/call) plus
one more per call frame, for ~12 atomic RMW pairs per fib call --
~350M atomic operations at fib(35).

## (a) Per-fib-call DREAM cost breakdown

`erlc -S fib.erl` -- the recursive clause (label 4) body:

```
{test,is_integer,{f,1},[{x,0}]}.
{test,is_ge,{f,1},[{tr,{x,0},...},{integer,2}]}.
{gc_bif,'-',{f,0},1,[{x,0},{integer,1}],{x,1}}.   % N-1
{allocate,1,2}.
{move,{x,0},{y,0}}.                                % save N
{move,{x,1},{x,0}}.                                % arg = N-1
{call,1,{f,2}}. % fib/1                             % fib(N-1)
{gc_bif,'-',{f,0},1,[{y,0},{integer,2}],{x,1}}.   % N-2
{move,{x,0},{y,0}}.                                % save fib(N-1)
{move,{x,1},{x,0}}.                                % arg = N-2
{call,1,{f,2}}. % fib/1                             % fib(N-2)
{gc_bif,'+',{f,0},1,[{y,0},{x,0}],{x,0}}.         % sum
{deallocate,1}.
return.
```

Plus the clause head: `{select_val,{x,0},{f,4},[0->f3,1->f3]}` dispatched
on entry. That is the 11 instructions/call we measured (select_val,
is_integer, is_ge, 3x gc_bif, allocate, 4x move, deallocate, return,
2x call -- minus the always-taken leaf clauses).

Per-instruction overhead, every instruction, before the opcode body even
runs (`lib.rs:6010-6040`, function `ProcessImpl::run`):

- `lib.rs:6011` -- `Arc::clone(&self.cur_module)`: **atomic increment**
  (and a matching atomic decrement when `module_arc` drops at end of
  iteration). Measured 11/call. This clone exists only to satisfy the
  borrow checker: `dispatch_instr` takes `&mut self`, so the code clones
  the `Arc` to get a `&DreamModule` that outlives the `&mut self` borrow.
- `lib.rs:6012` -- `module_arc.instructions.get(self.process.ip)`:
  bounds-checked `Vec` index returning `Option<&Instruction>`. One
  branch + one length compare per instruction.
- `lib.rs:6022-6023` -- `P::CostModel::cost(instr)` (a `match` over
  ~150 variants, `#[inline(always)]`) then `fcalls.saturating_sub`.
- `lib.rs:6025-6037` -- preemption check (cheap for the no-yield pool;
  `should_yield` is a dead branch there).
- `lib.rs:6040` + `6262` -- `dispatch_instr` -> `match instr { ~132
  arms }`. Each arm is a thin delegate to an `op_*` method.

Per-opcode body costs that matter for fib:

- **`op_move` (`lib.rs:6899`)**: `eval_operand` (clones the source
  Term -- `Int` clone) then `store_register`. 4 moves/call = 4 Int
  clones/call. Both `eval_operand` and `store_register` bounds-check
  the register index (`lib.rs:15123-15139`, `15157-15177`).
- **`op_gc_bif2` (`lib.rs:10724`)**: per arithmetic op:
  - `record_gc_live` (cheap, writes an `Option<u16>`),
  - **two `assert!`** (NOT `debug_assert!`, so live in release):
    `!self.is_pdict_bif(*bif)` and a `bif_table.entry_view(*bif)` arity
    check (`lib.rs:10743-10751`). `entry_view` indexes the entries vec
    and constructs a `BifEntryView` -- per gc_bif2, in release.
  - `eval_operand(a)` + `eval_operand(b)`: **2 Int clones** into a
    temporary `[av, bv]`,
  - `self.bif_table.dispatch(*bif, &[av, bv])` (`lib.rs:10754`):
    indirect call through `entries[idx].func` -- a `fn(&[Term])` pointer.
  - Inside that shim (generated by `#[bif]`, `bif-macro/src/lib.rs:719,
    726`): **`args[i].clone()` again** for each arg -> **2 more Int
    clones**, then the real `bif_add`/`bif_sub` body (`arith.rs:101,181`)
    which is a clean `checked_add`/`checked_sub` fast path.
  - So each `+`/`-` costs ~4 Int clones (2 in `op_gc_bif2`, 2 in the
    shim) and one indirect call. 3 gc_bif/call = ~12 clones... measured
    total is 10.5, so the compiler elides some, but the double-clone
    through the slice is real and visible in the count.
- **`op_call` (`lib.rs:7100`)**: pushes a `ReturnFrame` containing
  `Some(Arc::clone(&self.cur_module))` -- **1 atomic increment per call**
  (measured 1.0/call) -- then `resolve_label` (HashMap lookup, below).
- **`op_return` (`lib.rs:6914`)**: pops the frame; the
  `frame.return_module: Option<Arc<DreamModule>>` drops -> **1 atomic
  decrement**. Also checks `self.process.trace_flags != 0` (cheap).
- **`op_select_val` (`lib.rs:11379`)**: linear scan of the case list
  with `*case_val == v` (Term `==`), then `resolve_label`.
- **`resolve_label` (`lib.rs:15237`)**: `module.label_offsets.get(&label)`
  -- a `std::collections::HashMap<Label, usize>` lookup with the **default
  SipHash hasher** over a `u32` key (`ir/src/lib.rs:2555`, `Label(pub
  u32)` at `ir/src/lib.rs:80`). Hit on every `call` (2/call), every
  `return`'s caller is restored by stored ip (no lookup), `select_val`
  (1/call), and any guard branch. ~3 SipHash lookups/call.
- **Guards `is_integer` / `is_ge` (`dispatch/guards.rs:111,141`)**:
  each `eval_operand`s its source(s) -> Int clones, computes a
  predicate, advances. ~3 more Int clones/call.

## (b) Ranked dispatch-loop costs (with evidence)

Ranked by expected aggregate cost on fib, highest-signal first.

### 1. Small integers are NOT immediate -- every fib op clones a boxed `Term`

**Evidence:** 10.5 `Term::clone`/call, **100% of them `Int`** (measured).
`Term` is `#[repr(transparent)]` over `Repr` (`term.rs:649`), but `Repr`
is a ~16-variant enum whose largest variants (`BigInt`, `Tuple`,
`HamtMap`, `Cons(Box)`, `Map`) force a wide discriminated union; an
`Int(i64)` lives in that same wide layout. Worse, `Term` has a **manual
`Drop` impl** (`term.rs:1140`) that runs `matches!(self.0, Repr::Cons(_))`
on every drop, and a **manual `Clone` impl** (`term.rs:3142`) that
matches all variants. So even copying a small integer cannot be a
`memcpy`/register move -- it is a match + branch + a non-trivial drop
glue on the temporary's destruction.

C BEAM: small ints are immediate tagged words (`is_both_small`,
`arith_instrs.tab:73`; `_TAG_IMMED1_SMALL`). `+`/`-` on smalls is
tag-bit ALU with `__builtin_add_overflow` (`arith_instrs.tab:106`),
fully inlined into the instruction, zero clones, zero memory traffic.

This is the single largest delta for fib. It compounds into #3 and #5.

### 2. One `Arc::clone(cur_module)` per instruction (atomic RMW pair / instr)

**Evidence:** 2,670,628 `Arc::clone` for 2,670,628 instructions in
fib(25) -- exactly 1:1 (measured). `lib.rs:6011`. Each is an atomic
increment now plus an atomic decrement when `module_arc` drops at the
bottom of the loop body. ~24M atomic RMW ops for fib(25), ~640M at
fib(35). The clone is pure borrow-checker tax: `cur_module` is *already*
an `Arc` field on `self`; the clone exists only because `dispatch_instr`
borrows `&mut self` and the code wants a `&DreamModule` that survives
that borrow.

C BEAM holds the module/code base in a register; instruction fetch is a
pointer deref, no refcount.

### 3. Arithmetic routed through the generic BIF table (indirect call + double clone)

**Evidence:** `op_gc_bif2` (`lib.rs:10752-10754`) clones both operands
into `[av, bv]`, then `bif_table.dispatch` does an **indirect call**
through a `fn(&[Term])` pointer (`bif-erlang/dispatch.rs:483`), and the
`#[bif]` shim clones **each arg again** out of the slice
(`bif-macro/src/lib.rs:719/726`). That is the source of the "double
Int-clone per operand" visible in the 10.5/call figure. Plus two
**release-mode `assert!`** per gc_bif2 (`lib.rs:10743-10751`), each
doing a `bif_table.entry_view` lookup.

C BEAM inlines `+`/`-`/comparison directly into the instruction body
(`arith_instrs.tab`); there is no call, no slice, no second copy.

### 4. `resolve_label` is a SipHash `HashMap` lookup on a `u32` key

**Evidence:** `resolve_label` (`lib.rs:15237`) ->
`label_offsets.get(&label)` on `HashMap<Label, usize>` with the
**default SipHasher** (`ir/src/lib.rs:2555`; `Label(pub u32)`,
`ir/src/lib.rs:80`). Hit ~3x/call on fib (2 calls + 1 select_val).
SipHash on a 4-byte key is ~tens of cycles; a direct-threaded VM resolves
the target once at load and stores the offset/pointer in the instruction.

### 5. Register access bounds-checks + clones on every read/write

**Evidence:** `eval_operand` (`lib.rs:15117`) bounds-checks `idx <
x_regs.len()` then `x_regs[idx].clone()`; `store_register`
(`lib.rs:15152`) bounds-checks then writes. `x_regs` is a heap `Vec<Term>`
of `X_REG_COUNT` (1024) slots (`lib.rs:4513`), not an inline array, so
each access is a pointer-chase + bounds branch. Reads always clone
(#1). C BEAM keeps `reg` in a machine register and indexes without bounds
checks (validated at load).

### 6. Per-instruction `cost()` match + the ~132-arm dispatch match are not jump-threaded

**Evidence:** `dispatch_instr` (`lib.rs:6262`) is a Rust `match` over
~132 `Instruction` variants. LLVM *may* lower a dense match to a jump
table, but the two-level structure (loop -> `dispatch_instr` -> `op_*`
method, each returning `Result<DispatchStep, InterpError>`) plus the
per-instruction `cost()` match (`lib.rs:624`) means dispatch is not the
single computed-goto C BEAM uses (`beam_emu.c:70` `goto
*((void*)BeamCodeAddr(Rel))`, direct-threaded). The `DispatchStep` /
`Result` return on the hot path forces a tag check after every opcode
before the next fetch. Lower confidence that this dominates (the clones
and atomics almost certainly do) but it caps the ceiling.

## (c) Optimization targets (code + mechanism)

Mapped to the ranked costs:

1. **Make small integers immediate / make `Int` clone trivial.**
   Two sub-options, in order of payoff vs. risk:
   - *Cheapest first step:* derive `Copy` is impossible (boxed
     variants), but the manual `Clone`/`Drop` can be made branch-light:
     give `Term` a `#[derive(Clone)]`-equivalent fast path where
     `Int`/`Float`/`Atom`/`Nil` clone is a plain field copy, and gate the
     manual `Drop` so non-`Cons` terms are statically known no-op. The
     `Drop` already early-returns for non-`Cons` (`term.rs:1144`); the
     remaining cost is that `Drop` existing at all blocks `Copy` and
     forces drop-glue. Measure whether removing the manual `Drop` (and
     handling long-list drop iteratively elsewhere) lets `Int` round-trip
     as a trivially-copyable value.
   - *Real fix:* NaN-boxed / tagged-immediate `Term` so `Int`, `Atom`,
     `Nil`, small `Pid`/`Port` are a single `u64` with no heap, no
     box, no drop glue -- matching C BEAM's tagged-word model. This is
     the substrate-level change; everything else (#3, #5) shrinks once a
     small-int clone is a register move.

2. **Hoist the `cur_module` `Arc` out of the per-instruction loop.**
   `lib.rs:6011`. The active module changes only on cross-module
   call/return. Fetch instructions via a borrow of `self.cur_module`
   (restructure `dispatch_instr` so it does not need `&mut self` to
   coexist with `&DreamModule` -- e.g. pass `&DreamModule` in, split the
   process state from the module handle, or hold a raw `*const
   DreamModule`/index re-derived only when `cur_module` is reassigned).
   Target: zero atomic ops per instruction; bump only on actual module
   switch. Eliminates ~24M atomic RMW pairs per fib(25).

3. **Inline small-int arithmetic + comparison into the opcode bodies.**
   In `op_gc_bif2` / `op_gc_bif1` (`lib.rs:10724/10788`) add a fast path:
   when both operands are `Int` and the BIF is `+`/`-`/`*`/comparison,
   compute inline with `checked_*` and skip `bif_table.dispatch`
   entirely (no slice, no indirect call, no shim re-clone). Also convert
   the two release `assert!` (`lib.rs:10743-10751`) to `debug_assert!`
   -- they run an `entry_view` lookup on every gc_bif2 in release for a
   defense that only guards an IR-lowering bug. Mirrors C BEAM's
   `arith_instrs.tab` inlining.

4. **Resolve labels at load time; drop the runtime HashMap lookup.**
   Pre-resolve `Call`/`CallOnly`/`SelectVal` targets to instruction
   offsets (or raw indices) during IR lowering (`ir/src/lower.rs`
   already builds `label_offsets`), so `op_call`/`op_select_val` read a
   `usize` field instead of calling `resolve_label`. If a runtime lookup
   must remain, swap `HashMap<Label, usize>` to a `Vec<usize>` indexed by
   label id (labels are dense small `u32`) or an `FxHashMap` -- SipHash
   on a `u32` key is pure waste.

5. **Cheaper register file.** Make `x_regs` a fixed inline array (or at
   least skip bounds checks on loader-validated bytecode -- the trust
   model already trusts loaded bytecode). Combined with #1, register
   reads stop cloning and stop bounds-checking.

6. **(Ceiling, do last) Flatten dispatch.** Consider folding `op_*`
   bodies that are hot (move, call, return, gc_bif, select_val) back
   inline and removing the per-instruction `cost()` match by precomputing
   per-instruction cost at load (store a `u8` cost beside each
   instruction). A full direct-threaded rewrite (computed goto) is a
   larger swing and should follow only after #1-#5, since most of the
   125x is data movement, not branch misprediction.

## (d) Recommended single-stream optimization sequence

Ordered lowest-risk / highest-signal first. Re-measure `cargo bench -p
dreamvm --bench fib` after each step; the per-call clone/atomic counters
(re-add the temporary instrumentation if needed) are the leading
indicators.

1. **Drop the per-instruction `cur_module` `Arc::clone`** (#2 / target 2).
   Localized to `ProcessImpl::run` (`lib.rs:6010-6040`) and the
   `dispatch_instr` borrow shape. No semantic change, no term-model
   change. Kills ~12 atomic RMW pairs/call. Lowest risk, immediate signal.

2. **Inline Int `+`/`-`/comparison in `op_gc_bif*`; demote the two
   `assert!` to `debug_assert!`** (#3 / target 3). Localized to
   `op_gc_bif1/2` and the guard helpers. Removes the indirect call and
   the double-clone-through-slice for the 3 gc_bif/call. Behaviour is
   identical (same fast path the BIF body already takes); the differential
   oracle covers correctness.

3. **Pre-resolve labels at load; index a `Vec`/`FxHashMap` instead of
   SipHash** (#4 / target 4). Touches `ir/lower.rs` + `resolve_label`
   call sites. Removes ~3 SipHash lookups/call.

4. **Make small-int / atom `Term::clone` trivial** (#1 / target 1, step
   1): branch-light clone + neutralize drop glue for non-`Cons`. Stays
   inside `dreamvm-term`; measure whether `Term` can shed its manual
   `Drop` (moving iterative list-drop to an explicit reaper) so `Int`
   becomes effectively `Copy`. Medium risk (touches the foundation type
   every crate depends on) -- gate behind the differential oracle.

5. **Register-file bounds-check elision + inline array** (#5 / target 5).
   After #4 lands so the win is visible.

6. **Tagged-immediate / NaN-boxed `Term`** (#1 / target 1, real fix) and
   **dispatch flattening** (#6 / target 6). The substrate-level swings.
   These are the highest-payoff and highest-risk; sequence them last,
   once #1-#5 have proven how much of the 125x is data movement vs.
   dispatch shape. Each needs its own ADR-grade design pass and full
   differential re-run.

## Confidence

- **#1 (immediate small ints) -- high.** Directly measured: 100% of fib's
  clones are `Int`, 10.5/call, through a boxed `Term` with manual
  Clone+Drop. C BEAM's immediate-tag model is the canonical fix.
- **#2 (per-instr Arc clone) -- high.** Measured 1:1 with instruction
  count; the clone is provably borrow-checker tax, not a semantic need.
- **#3 (BIF-table arithmetic) -- high.** Code-traced double-clone +
  indirect call + release `assert!`s; the `args[i].clone()` in the shim
  is verbatim in `bif-macro`.
- **#4 (SipHash label lookup) -- high that it is waste, medium on
  magnitude.** Definitely a default-hasher `u32` lookup ~3x/call; exact
  cycle share unmeasured without per-region timing.
- **#5 (register bounds/clone) -- medium-high.** Code-traced; overlaps
  with #1 (the clone half disappears once #1 lands).
- **#6 (dispatch flattening) -- medium.** LLVM likely already builds a
  jump table for the match; the `Result`/`DispatchStep` tag check per op
  is real but probably second-order to the clones and atomics. Treat as
  ceiling work, validate empirically before investing.

Overall: the 125x is dominated by **data movement** (Int clones through a
boxed term, atomic refcount churn, double-clone through the BIF slice),
not by branch-prediction / dispatch shape. The first three sequence
steps are low-risk and localized and should recover a large fraction
before any term-representation surgery.
