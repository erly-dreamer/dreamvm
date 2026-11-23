# 0003: BIF macro discipline

Status: Accepted
Date: 2026-05-26

## Context

DREAM ships ~250 BIFs by v0.5 (the subset needed for Phoenix
LiveView clustered). Hand-rolling each BIF as a Rust function with
manual dispatch wiring is repetitive and error-prone; the design
exploration converged on a procedural macro that handles the
dispatch glue, the reduction-cost annotations, and the
trap-and-resume integration uniformly.

The headline shape:

```rust
#[bif(module = "erlang", name = "abs", arity = 1, cost = 1)]
fn abs(arg: Term) -> Result<Term, BifError> {
    // ...
}
```

The macro generates the dispatcher entry, the inventory
registration (for normal BIFs), the reduction-accounting wrapper, and
the panic-isolation harness.

## Decision

From v0.2 onward, all BIFs DREAM ships are written via the `#[bif]`
attribute macro provided by `dreamvm-bif-macro`. The macro is
responsible for:

- **Dispatch glue.** Generating the BIF entry function with the
  canonical `(Args, Process) -> Result<Term, Exception>`
  signature.
- **Inventory registration.** Each normal BIF registers itself in the
  global BIF table at startup via the `inventory` crate; no manual
  registration list to maintain. `inventory::submit!` is **suppressed
  for `wants_process = true` BIFs**: those need `&mut ProcessTable`
  access the inventory shim cannot provide, so they are hand-wired into
  the crate's `PROCESS_BIF_REGISTRY` instead. The `cargo xtask
  check-bif-duplicates` gate enforces that every `wants_process` BIF
  appears in a process registry (a missing entry is a silently-dead
  BIF, e.g. the `binary_to_term/2` regression that gate now catches).
- **Reduction-cost annotation.** Every BIF declares its reduction
  cost (`cost = N`); the cost is applied before the BIF body runs.
- **Panic isolation.** Panics inside a BIF body are caught
  (`catch_unwind`) and converted to an `error:rust_panic` Erlang-side
  exception; the interpreter does not crash.
- **Spec-checked module load** (v0.4+). When the BIF inventory is
  registered, the loader can use the declared specs to validate
  that loaded `.beam` files reference BIFs with matching arities.

The v0.1 milestone is the exception: `dreamvm-bif-erlang` ships
v0.1 with hand-written BIFs to avoid the macro becoming a v0.1
critical-path dependency. The hand-written code is replaced at v0.2
when `dreamvm-bif-macro` ships; the hand-written shape is structured
to make the rewrite a search-and-replace.

The macro lives in `dreamvm-bif-macro` (proc-macro crate); the
trait surface it generates against lives in `dreamvm-term` (the
`Term` type) and `dreamvm-error` (the `Exception` type).

## Consequences

- New BIFs require ~10 lines of code: the attribute + the function
  body. Boilerplate is amortized into the macro.
- The BIF inventory is verified at build time (the macro generates
  `inventory::submit!` calls); duplicate definitions fail at
  compile, not at first call.
- The macro is one of DREAM's load-bearing pieces of compile-time
  machinery; changes to it ripple. The macro itself ships with a
  full test suite.
- The macro is opt-in for native Rust extension BIFs too: external
  crates can use `#[bif]` to register BIFs against a running
  DREAM instance.
- v0.1's hand-written BIFs are technical debt that gets paid down at
  v0.2. Recorded in the dreamvm-bif-erlang scope doc.

## Amendments

**v0.2 exception (added 2026-05-26):** the 3 v0.2 process BIFs
(`erlang:spawn/3`, `erlang:send/2`, `erlang:self/0`) are hand-written.
They require `&mut ProcessTable` access that the macro's current wrapper
signature (`fn<P, Proc>(process: &mut Proc, args: &[Term])`) does not
expose. The macro extension `#[bif(wants_process = true)]` will lift this
restriction at v0.3 when the multi-threaded scheduler redesigns `ProcessTable`
access (`Arc<Mutex<...>>` vs `RefCell` vs sharded). Locking the macro
signature now would freeze a shape that has to change at v0.3 anyway.

**v0.5 exception (added 2026-06-04): `dreamvm-bif-pg` exemption is
permanent**, not deferred. The 5 hand-rolled BIF crates that completed
the `#[bif]` migration this milestone (`dreamvm-bif-asn1` /
`dreamvm-bif-crypto` / `dreamvm-bif-file` / `dreamvm-bif-ssl` /
`dreamvm-bif-inet`) all use the free-function shim model the macro
emits. `dreamvm-bif-pg` does not: pg BIFs are struct methods on
`PgBifDispatch<A>` / `PgHostBifDispatch` carrying live async
infrastructure (`Arc<PgScope>`, `PgHostHandle`, `Arc<AtomTable>`).
The `#[bif]` macro generates free-function shims that explicitly
reject `self` receivers, and the macro target requires a `BIF_REGISTRY`
static which pg does not have (struct-dispatch is the correct ADR for
stateful BIFs backed by live channels). Promoting pg's BIFs to the
free-function shape would force the live infrastructure into a thread-
local (or worse, a global) — the inverse of the scheduler-on-its-own-
thread direction. The principled exemption stands: struct-dispatch is
the right shape for stateful BIFs; the macro does not need to absorb
it. Task #74 (`dreamvm-bif-pg macro migration`) closed by this
amendment.

**Pre-0.1 adaptive reduction amendment:** Static `#[bif(cost = ...)]`
attributes and `dreamvm-bif-macro`'s compile-time cost DSL were retired in
favor of single-authority runtime adaptive reduction calibration in
`dreamvm-core-bif` / `dreamvm-core-exec` (`RealDriver` two-tier CPU-time
sampling over shallow `O(1)` argument byte-weights, `SimDriver` deterministic
`1 + extra_reds`, and direct `BifCtx::{charge_bytes, charge_items, charge_work}`
helpers). `#[bif]` now rejects `cost = ...` at compile time and emits
`CoreBifRegistration` entries with `base_cost: 1` as the initial cold seed.

## What this does not say

- The macro does not own BIF semantics. It owns the **wiring**.
  BIF correctness is the BIF author's job; the macro generates the
  glue.
- The macro does not commit to a specific cost-accounting model.
  The reduction cost is per-BIF and named explicitly; the model
  for combining costs across a chain of BIFs is the scheduler's
  concern.
