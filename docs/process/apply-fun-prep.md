# apply_fun prep brief for #54 implementation

**Date**: 2026-06-04 | **Status**: Design review complete; code is ready for implementation | **Depends on**: #4 chunks 1-3 landing first (BifReturn enum + Process.pending_trap)

## 1. Call sites: apply_fun dispatch entry points

The real body lives in `crates/dreamvm-interp/src/lib.rs`:

| File:Line | Symbol | Role | Notes |
| --- | --- | --- | --- |
| 3130-3160 | `fn apply_fun` (public wrapper) | Depth guard; re-entry point | Checks APPLY_FUN_MAX_DEPTH, increments/decrements counter |
| 3167-3613 | `fn apply_fun_inner` (real body) | Recursive dispatch | Calls `dispatch_loop::<P>` at lines 3305 and 3529; uses `preemptible = false` |
| 3262 | dispatch_loop call (external-fun) | Inner loop entry | Pre-emption suppressed; `ModuleNotLoaded` retry loop 3304-3347 |
| 3529 | dispatch_loop call (regular-closure) | Inner loop entry | Pre-emption suppressed; `ModuleNotLoaded` retry loop 3528-3579 |
| 3301, 3475 | APPLY_FUN_RETURN_SENTINEL push | Call stack barrier | Marks closure boundary for Return opcode to detect (lines 4745, 5327, 6400, 6493) |
| 3589-3612 | `apply_fun_interp_fault` promotion | Error handler | Lines 3589-3612: non-Exception `InterpError` becomes synthetic atom error |

Trait layer (layer 5):

| File:Line | Symbol | Role |
| --- | --- | --- |
| `crates/dreamvm-bif-traits/src/lib.rs:94-99` | `trait BifProcess::apply_fun` | Public surface; no depth guard here |

## 2. HO BIF intercepts currently using apply_fun

Only three BIFs call `process.apply_fun(...)` directly:

| File:Line | BIF | arity | Iteration state | Loop structure |
| --- | --- | --- | --- | --- |
| `crates/dreamvm-bif-maps/src/higher_order.rs:96` | `maps:update_with/3` | 3 | `(pairs: Vec<(Term,Term)>, key, idx)` | Single fun call; no loop |
| `crates/dreamvm-bif-maps/src/higher_order.rs:134` | `maps:update_with/4` | 4 | `(pairs: Vec<(Term,Term)>, key, idx)` | Single fun call; no loop |
| `crates/dreamvm-ets/src/registry.rs:1052` | `ets:foldl/3`, `ets:foldr/3` via `fold_objects` | 3 | `(objects: Vec<Term>, next_idx, acc, fun_term, kind)` | Loop: all objects iterated (lines 1048-1058) |

**Historical context**: The `crates/dreamvm-bif-erlang/src/telemetry.rs` intercepts (lines 40-87: attach/4, attach_many/4, detach/1, execute/2, execute/3) are **not** real HO BIFs. They short-circuit to return `ok` before any apply_fun call. The reason: OTP's `telemetry.beam` body invokes handlers via `CallFun` (user-module dispatch path), and those handlers park on gen_server calls. The intercepts exist as a band-aid (per section 1.a of the design doc) only until apply_fun can park. Once #54 lands, the intercepts can be removed and OTP's `do_execute/4` will walk the handler list without hitting `apply_fun_interp_fault`.

The five user-module `maps:*` HO BIFs (map/2, filter/2, fold/3, foreach/2, filtermap/2) were already dropped from native BIFs (see `crates/dreamvm-bif-maps/src/higher_order.rs:39-58`); their funs run via `CallFun` from `.beam` body bytecode, not BIF-internal apply_fun, so closures park cleanly along the regular receive path. They are not blockers for #54.

## 3. What happens when apply_fun_interp_fault fires today

**Current path**: When `apply_fun_inner`'s inner dispatch_loop returns any non-Exception `InterpError`, the Rust stack frame is lost.

Lines 3589-3612 show the fault handler:

```rust
result.map_err(|interp_err| match interp_err {
    InterpError::Exception(exc) => exc,
    other => {
        // Format the error as a synthetic atom
        let atom = erly_symbols::Atom::from_utf8(
            format!("apply_fun_interp_fault:{other:?}").as_bytes(),
        )
        .unwrap_or_else(|_| {
            erly_symbols::Atom::from_utf8(b"apply_fun_interp_fault")
                .expect("valid ASCII atom")
        });
        dreamvm_error::Exception::error(Term::atom(atom))
    }
})
```

**What signals trigger the fault**:
- `InterpError::WaitingForMessage` -- closure called `receive` (the load-bearing case for #54)
- `InterpError::WaitingForTimeout` -- closure called receive with timeout
- `InterpError::Yielded` -- reduction budget exhausted mid-closure
- `InterpError::Trapped` -- closure called a trapping I/O BIF (e.g., `gen_tcp:recv`)
- `InterpError::ModuleNotLoaded` -- handled specially in retry loop, never reaches fault handler

Lines 3594-3602 document the current v0.4 shape: exception unwinding respects the `APPLY_FUN_RETURN_SENTINEL` barrier (see `raise_exception`), so supervisor restarts that catch exceptions no longer trip the gap. But closures that genuinely park remain a v0.5+ concern.

## 4. Iteration-state shapes needed for resume

When #54 lands, each HO BIF will emit `BifReturn::ApplyFunCall { cont }` carrying its iteration state. The design doc proposes a tagged enum in `dreamvm-bif-traits`:

**`ApplyFunContinuation` enum** (to be defined at layer 5):

```rust
pub enum ApplyFunContinuation {
    MapsUpdateWith3 {
        pairs: Vec<(Term, Term)>,
        key: Term,
        idx: usize,
    },
    MapsUpdateWith4 {
        pairs: Vec<(Term, Term)>,
        key: Term,
        idx: usize,
    },
    EtsFold {
        objects: Vec<Term>,
        next_idx: usize,
        acc: Term,
        fun_term: Term,
        kind: EtsFoldKind,  // {Left, Right} -- traversal order
    },
}

pub enum EtsFoldKind {
    Left,
    Right,
}
```

**Resume shape**: On wake, the dispatcher re-invokes the HO BIF with:
- The saved continuation (enum variant with captured state)
- The closure's result (X[0] at APPLY_FUN_RETURN_SENTINEL pop)

Each BIF implements a resume hook (via trait `HoBifResume` or match arm at the dispatcher):
- Thread the closure result into the accumulator
- Bump the iteration index (or mark done if at end)
- Either emit another `ApplyFunCall { cont: next_iteration }` or return `Term(final_result)`

## 5. Cross-reference against design doc chunk boundaries

The design doc is current and valid. Key alignment points:

### Chunk 1 (already landed as #84)
**Status**: LANDED. The BifReturn enum at `crates/dreamvm-error/src/lib.rs:64-81` now has both `Term` and `Trap` variants. The "no BIF emits Trap yet" note is correct; the type is ready, awaiting chunk 3.

### Chunk 2 (prerequisite for #54)
**Status**: NOT STARTED. Process field needed:
- Add `Process.pending_apply_fun: Option<PendingApplyFun>` (sibling to existing `Process.pending_trap: Option<TrapFuture>` at line 586)
- Define `PendingApplyFun { continuation: ApplyFunContinuation, wait_signal: Option<WaitSignal> }`
- Define `WaitSignal { Receive { resume_ip }, ReceiveTimeout { resume_ip, timeout_ip, timeout_ms }, Yielded { resume_ip }, AsyncTrap { resume_ip, future } }`

The design doc's "pending_trap and pending_apply_fun are siblings; only one is Some at a time" invariant is important. Document it near the field def (per audit point Q5 and 2026-06-04 note: add a `debug_assert!` in the wake path to enforce trap-closer-to-running invariant).

### Chunk 3 (the big one; prerequisite for chunks 4-5)
**Status**: NOT STARTED. This is where the action happens:
- Rewrite `apply_fun_inner` to: (a) set up closure entry on `self.ip`, (b) return `BifReturn::ApplyFunCall { cont }` instead of recursing into dispatch_loop
- Wire the new `Ok(BifReturn::ApplyFunCall { cont })` arm at all six BIF-dispatch sites (lines 5190, 5690, 6245, 8524, 8764, 9023) + the Apply/ApplyLast path
- Wire `APPLY_FUN_RETURN_SENTINEL` pop (dispatch_loop return with empty call stack) to: (a) check `pending_apply_fun.is_some()`, (b) take the continuation, (c) call the HO BIF's resume hook, (d) re-enter the dispatch loop for the next iteration (or halt if done)
- Remove the `apply_fun_interp_fault` promotion arms (lines 3308-3320 and 3546-3568 in current code; will shift after rewrite)
- Delete the `preemptible = false` flag from both dispatch_loop calls (lines 3310 and 3529)

**DoD**: Synthetic stub HO BIF that returns `BifReturn::ApplyFunCall { cont: <test-cont> }`. Test that (i) dispatcher installs pending_apply_fun, (ii) closure runs through normal dispatch_loop, (iii) APPLY_FUN_RETURN_SENTINEL pops and observes the continuation, (iv) resume hook is called with continuation preserved. No real HO BIF migration yet (that's chunks 4-5).

### Chunks 4 & 5 (HO BIF migration)
**Status**: NOT STARTED. Port `maps:update_with/{3,4}` and `ets:foldl/foldr` to emit `BifReturn::ApplyFunCall` and implement resume hooks. Each chunk is a single-session effort once chunk 3 is solid.

### Chunk 6 (telemetry cleanup)
**Status**: DEFERRED. Drop telemetry intercepts once chunks 1-5 land. Low-risk cleanup; only blocks if Phoenix's boot path depends on handler firing (it does not at v0.5).

### Chunk 7 (optional depth-cap retirement)
**Status**: DEFERRED. `APPLY_FUN_MAX_DEPTH` guard (line 3153) defended native stack growth. With recursion gone, it no longer has that role. Keep as logical-nesting defense or remove based on test suite feedback. Low priority.

### Alignment: Design doc's "ApplyFunCall { cont }" vs BifReturn enum

The design doc says (section 3c, audit 2026-06-04):
> "Only `ApplyFunCall { cont }` ships in chunk 1; the wait-signal classification is a `PendingApplyFun` field populated at park time, not a variant of `BifReturn`."

**Current reality**: BifReturn (chunk 1, #84) has `Term` and `Trap` but NOT `ApplyFunCall` yet. The design doc is correct: `ApplyFunCall` should be added in chunk 3 as part of the dispatcher arm wiring. Section 3c's decision to keep `wait_signal` separate (on `PendingApplyFun`, not on the return variant) is sound; the BIF doesn't know *why* the closure parked at return time; the scheduler observes that at the `Err(InterpError::*)` arm.

**Design decision**: The design doc explored two options for continuation resume dispatch (Q1):
- (a) Function pointers carried in the enum variant
- (b) Hard-coded match at the sentinel arm (`MapsUpdateWith3 => maps_update_with_3_resume`)
- (c) HoBifResume trait with vtable

**Forced choice**: Take (b) at chunk 3 (simplest; tight coupling acceptable for small BIF set). Refactor to (a) if set grows past 5 BIFs. Consequence: adding a new HO BIF requires editing the dispatcher's match.

## 6. Current blockers for #54

**Blocker 1: apply_fun runs on Rust stack**
- Both dispatch_loop calls (lines 3305 and 3529) pass `preemptible = false`, suppressing yield actions
- The Rust stack frame IS the HO iteration state; when the closure yields, the BIF state is lost
- Solution: Chapter 3 flattens apply_fun_inner, moves closure entry setup off the recursion and onto the normal dispatch loop (which is already preemptible)
- Status: Unblocked by design; chunk 3 removes recursion entirely

**Blocker 2: WaitingForMessage/WaitingForTimeout/Yielded/Trapped = fault**
- When the inner dispatch_loop returns any of these, the HO BIF's Rust frame is gone
- Today: promoted to synthetic `apply_fun_interp_fault` error (lines 3589-3612)
- Solution: #54 chunk 2 introduces `PendingApplyFun` slot; chunk 3 dispatcher saves it instead of promoting to fault
- Status: Unblocked by design; slots defined in Process, dispatcher wiring in chunk 3

**Blocker 3: preemptible = false starves the scheduler**
- Long-running closures (ets:foldl over 100k entries) monopolise the slot
- Yield actions are suppressed; the closure runs to completion within the slot
- Solution: Chapter 3 runs closure through the normal dispatch loop (preemptible = true)
- Status: Automatic fallout of blocker 1 fix

**Blocker 4: ApplyFunContinuation enum not defined**
- Design doc specifies the shape; code doesn't yet have it
- Solution: Chunk 1 of #54 adds the enum to `dreamvm-bif-traits/src/lib.rs`
- Status: Straightforward; enum definition is small and non-invasive

**Blocker 5: BifReturn::ApplyFunCall variant doesn't exist**
- BifReturn has Term and Trap; no ApplyFunCall variant yet
- Solution: Chunk 1 of #54 adds the variant
- Status: Straightforward; variant definition is small, side-by-side with Trap

**Blocker 6: Dispatcher doesn't have an ApplyFunCall arm**
- The six BIF-dispatch sites (5190, 5690, 6245, 8524, 8764, 9023) match BifReturn::Term and unreachable BifReturn::Trap
- Solution: Chunk 3 adds the `Ok(BifReturn::ApplyFunCall { cont })` arm
- Status: Mechanical; each site gets a small `self.process.pending_apply_fun = Some(...)` block

**Blocker 7: APPLY_FUN_RETURN_SENTINEL sentinel doesn't call back to HO BIF**
- When the sentinel is popped (lines 4745, 4154, 5327, etc.), dispatch_loop returns with Halt
- Today: Halt kills the recursion and returns to apply_fun_inner, which returns to the HO BIF caller
- For #54: Halt is wrong; need to check pending_apply_fun and re-invoke the HO BIF with the continuation
- Solution: Chunk 3 adds conditional logic at the sentinel-pop arm to call the HO BIF resume hook
- Status: Key architectural change; requires careful handling of exception-in-flight case (Q2)

**Blocker 8: No HoBifResume trait or resume hook dispatch**
- Design doc Q1 proposes function pointers or trait dispatch for resume hooks
- Solution: Chunk 3 adds the dispatcher logic (hard-coded match per forced choice (b))
- Status: Depends on chunk 3 dispatcher work; not a separate blocker once chunk 3 is scoped

## 7. Tech debt and open questions needing resolution

### Q1 (design doc 8): Resume hook dispatch method
**Current decision**: Hard-coded match at the sentinel arm (option b). Consequence: dispatcher knows all HO BIF shapes. Future refactor: if set grows past 5 BIFs, switch to function pointers (option a) to decouple crates.

### Q2 (design doc 8): Exception handling in closure
**Current decision**: Sentinel-pop arm checks for exception-in-flight and discards pending_apply_fun cleanly (option a). The exception propagates through the HO BIF's caller without re-invoking the HO BIF. This is BEAM-faithful: a closure exception in ets:foldl aborts the fold and propagates to the foldl caller. No cleanup hook needed (none of the v0.5 BIF set needs it).

### Q3 (design doc 8): Reduction accounting
**Current decision**: Accept changed yield timing (option a). Closure reductions charge against the outer HO BIF's budget, matching OTP better. Differential testing vs OTP should confirm the observable yield timing is correct. Audit note (2026-06-04): add a reductions-per-fold baseline measurement before/after chunk 3 to avoid shipping unmeasured claims.

### Q4 (design doc 8): Six-trap-site generalization
**Current decision**: Don't force shared code. The six BIF-dispatch sites + the APPLY_FUN_RETURN_SENTINEL sentinel arm are structurally different (call vs return paths); forcing shared code would costume one or the other. Keep them separate.

### Q5 (design doc 8): ApplyFunCall -> Trap precedence
**Current decision**: No explicit precedence needed. Both fields (`pending_trap` and `pending_apply_fun`) can be Some simultaneously: the trap field represents the closure's I/O (inner, closer to running code), the apply_fun field represents the HO BIF's iteration (outer). The invariant: trap is polled before apply_fun at wake time. **2026-06-04 audit mandate**: Ship this as a debug_assert in the wake path, not just a doc comment. Specifically: when both are Some, the scheduler MUST poll the trap before consulting the apply_fun cont.

## Next agent: how to pick up

1. **Verify #4 chunks 1-3 are landed** (check for BifReturn::Trap in dreamvm-error and Process.pending_trap in dreamvm-process)
2. **Start #54 chunk 1**: Add `ApplyFunContinuation` enum to `dreamvm-bif-traits/src/lib.rs` (copy from design doc section 3b). Add `BifReturn::ApplyFunCall { cont: ApplyFunContinuation }` variant to `dreamvm-error/src/lib.rs`. Land with `cargo build --workspace` green; no behaviour change.
3. **Start #54 chunk 2**: Add `PendingApplyFun` struct and `WaitSignal` enum to `dreamvm-process/src/process.rs`. Add `pending_apply_fun: Option<PendingApplyFun>` field to Process (sibling to pending_trap). Land with field unused (None everywhere).
4. **Start #54 chunk 3**: This is the real work. Key sub-tasks:
   - Rewrite `apply_fun_inner` to set up closure entry and return `BifReturn::ApplyFunCall { cont }` instead of recursing
   - Add `Ok(BifReturn::ApplyFunCall { cont })` arm to all six BIF-dispatch sites
   - Add conditional logic at APPLY_FUN_RETURN_SENTINEL pop to check pending_apply_fun and call HO BIF resume hook
   - Remove apply_fun_interp_fault promotion arms
   - Delete `preemptible = false` flags
   - Write synthetic stub HO BIF test to verify end-to-end continuation preservation
5. **Start #54 chunk 4 & 5** (after chunk 3 is solid): Port real HO BIFs (maps:update_with, ets:foldl/foldr) to new shape. Each chunk is one session.
6. **Optional #54 chunks 6 & 7**: Drop telemetry intercepts (chunk 6); retire depth cap if tests allow (chunk 7).

---

**Prepared by**: File search specialist for Claude Code
**Context**: Read-only investigation of dreamvm apply_fun substrate prior to #54 implementation
**Input sources**:
- `/home/devuser/projects/dreamvm/docs/process/apply-fun-trap-substrate-design.md` (7-chunk design plan)
- `/home/devuser/projects/dreamvm/docs/process/trap-state-on-process-design.md` (prerequisite #4 design)
- `crates/dreamvm-interp/src/lib.rs` (apply_fun_inner implementation, APPLY_FUN_RETURN_SENTINEL handling)
- `crates/dreamvm-bif-maps/src/higher_order.rs` (maps:update_with call sites)
- `crates/dreamvm-ets/src/registry.rs` (ets:fold_objects call sites)
- `crates/dreamvm-error/src/lib.rs` (BifReturn enum)
- `crates/dreamvm-process/src/process.rs` (Process struct)

**Audit date**: 2026-06-04 (design doc audit revision current)
