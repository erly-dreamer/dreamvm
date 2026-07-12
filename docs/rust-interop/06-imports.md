# 06 -- Imports: calling BEAM from Rust

The other direction of the boundary: Rust code invoking Erlang/Elixir.
Two primitives cover every context; a macro ladder makes the common
case read like a function call; validation and failure are BEAM-honest.

## The two primitives

- **`eval`** -- run an MFA on a fresh, ephemeral, crash-isolated helper
  process (spawn + apply + monitored reply + teardown). Available from
  every context (fiber verb, `Node::eval`, blocking twin). Callee death
  is a typed error, never your crash; the helper is preemptible like
  any process. **This is the default.** (The off-VM half --
  `Node::eval` / `eval_blocking` over `HostOp::Eval`'s alias-reply
  runner -- LANDED v0.8 C3, WITH the criterion eval bench
  [`crates/dreamvm/benches/eval_roundtrip.rs`]: the full off-VM
  round-trip -- ingress push + idle-wake `Notify` + alias register +
  transient runner + `arith:add/2` + alias reply + decode -- measures
  **~3 us wall** on the landed path. The 0.8-0.9x cost figure below is an
  instructions:u ratio vs the resident gen_call hop (counters-not-wall);
  re-pinning THAT number is a `perf stat` A/B of this workload vs
  `gen_server_ping_pong`, a perf-harness follow-on -- not a criterion
  wall number.)
- **`call`** -- gen_call to an EXISTING process (`04-messaging.md`).
  From the suspendable contexts (fiber, in-scheduler) it parks via
  native selective receive; from off-VM contexts (async, thread,
  `Node`) replies route through a channel-backed alias (`03` "Who may
  suspend" is authoritative).

Plus the specialist: **inline `apply`** -- run the callee on YOUR
process, your reductions, no hop at all. Opt-in per import site, with a
hard no-suspend contract (below).

## The cost ladder (measured numbers, honest defaults)

`eval`'s isolation is CHEAP -- it is a different SHAPE than `call`,
not that hop plus a spawn surcharge. Measured (min-of-7,
instructions:u, boot-subtracted): the resident gen_call hop is ~94k
instructions on DREAM (a full `gen_server:call`, ~8.7x OTP); eval's
floor is ~74-83k (~7x OTP) -- **0.8-0.9x the resident hop, at or
slightly below it** -- because spawn + apply + monitored-reply +
teardown skips the gen_server/gen/sys framework layer the resident
hop pays, and process spawn/teardown costs less than that layer. OTP
shows the same ~1x relationship, so the finding is structural, not a
DREAM artifact. Consequence: **choosing eval over call is never a
performance decision** -- same order of magnitude everywhere; pick by
SHAPE (isolated one-shot vs stateful server). Two honest line items on
top of the in-VM floor for a Rust caller: the C4 copy-out of the reply
(O(term size)) and the host-op drain latency -- small, named,
off-the-hop-budget. (The full boundary cost model, incl. the two-tax
separation and the Rust-server-vs-OTP-server crossover, is
`15-performance.md`.) The ladder, restated by what each rung is FOR:

- **Rung 1 -- `#[import(inline)]`:** ~a function call -- the ONLY rung
  that changes the order of magnitude. For PURE, non-suspending hot
  functions (unit conversion, policy lookup). Ships together with its
  fault contract (below) -- never before.
- **Rung 2 -- served process + `call`:** for STATEFUL callees -- a
  long-lived process (either side of the boundary) you gen_call. A
  state decision, not a cost decision.
- **Rung 0 -- `eval` (default):** crash-isolated, preemptible,
  spawn-per-call, and measured to cost no more than a resident call.
  Use it freely; profiling, not rate-of-call heuristics, is what
  escalates an import off this rung.
- **Rung 3 -- pooled eval helpers: RESERVED, and demoted by the
  measurement.** With no spawn surcharge to collapse, pooling's only
  remaining case is contention/latency shaping under extreme load --
  evidence-gated harder than before. (The process-row alias-pooling
  rejection still does not forbid it; a pool mints fresh aliases.)

## The macro ladder

```rust
#[beam_module("Elixir.Skutter.Rules")]
mod rules {
    #[import]                                   // Rung 0: eval-backed
    pub(super) fn corridor_policy(zone: u32) -> Policy;

    #[import(inline)]                           // Rung 1: in-process apply
    pub(super) fn speed_limit(class: RobotClass) -> u32;
}
// call site:
let policy = rules::corridor_policy(env, zone)?;
```

Under it: L0 is the raw verbs; L1 is a `call!`-style one-off macro; L2
is `#[beam_module]` (the workhorse above); L3 is the typed service
client -- `Request` + `ServiceClient` (`04-messaging.md`) -- for
protocol-shaped surfaces where the server may be Elixir, Erlang, or
Rust indistinguishably.

Macro-spike-frozen grammar rules for L2 (each forced by prototyping,
not taste):

- **Imports always return `Result`.** A declared `-> u32` signature
  expands to `Result<u32, ImportError>` because the call boundary can
  fail (`undef`, a raised exception, timeout, or decode failure).
  Uniform call sites (`let x = m::f(env, a)?;`) beat saving one `?`;
  no bare-`T` call form is offered.
- **The declared return type is the actual BEAM reply shape.** A Rust
  `Result<T, E>` declaration is rejected because BEAM has no universal
  business-error protocol. If a function returns `{:ok, value}` or
  `{:error, reason}`, model that protocol as a decodable enum. This keeps
  application conventions separate from failures in the import boundary.
- **Rust visibility and docs survive expansion.** The macro injects
  `use super::*;`, so signature types resolve where the author wrote them. The
  generated module and wrappers keep their declared visibility and doc
  comments; nothing becomes public merely because it crosses into BEAM.
  Registration statics remain private implementation details.
- **Implementer note:** the body of `#[beam_module]` is extern-style
  items (body-less `fn` declarations) -- it parses via foreign-item
  machinery, not as a normal module.
- `#[import(inline)]` and any future rung markers are mutually
  exclusive per import, enforced with an error that explains both
  rungs.

## Validation: boot + reload, with an honest contract

What OTP guarantees about a call to a reloadable module: nothing --
a reload can drop an export and callers get `undef` at call time.
DREAM cannot promise more for the BEAM half without diverging, so the
contract is BEAM-parity failure plus tooling OTP never had:

1. **Boot check.** Registered imports are validated (existence + arity)
   at boot: a target in a LOADED module that is missing FAILS boot with
   the full list; a not-yet-loaded module warns and validates at its
   first load.
2. **Reload re-check.** The module-reload path re-validates the
   registered import set for that module (a per-module subset -- cheap)
   after install. A now-missing target emits a loud warning and lands
   in a stale-imports table.
3. **Introspection.** `dreamvm:native_info` lists currently-dangling
   imports, so "will this reload break my native callers" is a
   queryable question, not a 3am discovery.
4. **Runtime failure = `undef`.** If a stale import is called anyway,
   the helper's apply raises the ordinary `{undef, [{M,F,A,..}]}` --
   matchable, BEAM-shaped, surfaced as `ImportError::Undef`. (Precision
   matters here: the failure is `undef`, not `badfun`; `badfun` is
   reserved for stale captured fun VALUES, which the fun-handle path
   already reports faithfully.)

Default posture is WARN on a breaking reload -- refusing would diverge
from BEAM reload semantics and can brick a legitimate rolling deploy
where the caller updates in the same wave. A STRICT mode (config/CI
flag) refuses instead, for teams that want the gate. This posture and
the stale-import table belong to one VM, not the host process: two VMs
in one application may use different strict settings and their
`native_info` results cannot leak across the boundary. The
`DREAM_STRICT_IMPORTS` default is read when each VM is constructed.
Strict rejection happens before the candidate generation is visible
and returns the rejected module plus the complete missing-MFA list.

## The inline fault contract (R6)

Inline apply is the one re-entry that cannot suspend -- it runs on the
importing process's own stack. A callee that suspends (calls `receive`,
traps) raises the catchable `error:{inline_apply_suspended, MFA}` in
BOTH build profiles. This replaces the dormant debug-assert arm in the
shipped tree and ships WITH the first `#[import(inline)]`, never
before. The failure mode is documented at the attribute: marking an
import `inline` is an assertion about the callee's behavior, and a
routine Elixir refactor (the function starts calling a GenServer) turns
into this error -- catchable, named, and pointing at exactly the import
to demote to Rung 0/2.

## Hot-reload interaction (the seam, stated)

Typed imports are `Mfa`-resolved at call time, so a reloaded module's
NEW code serves the next import call -- imports are hot-reload-
TRANSPARENT in the direction BEAM developers expect. The reverse
promise (the import target never disappears) is exactly what the
validation contract above makes honest instead of false.
