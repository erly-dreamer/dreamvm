# 06 -- Imports: calling BEAM from Rust

The other direction of the boundary: Rust code invoking Erlang/Elixir.
Two primitives cover every context; a macro ladder makes the common
case read like a function call; validation and failure are BEAM-honest.

## The two primitives

- **`eval`** -- run an MFA on a fresh, ephemeral, crash-isolated helper
  process (spawn + apply + monitored reply + teardown). Available from
  every context (fiber verb, `Node::eval`, blocking twin). Callee death
  is a typed error, never your crash; the helper is preemptible like
  any process. **This is the default.**
- **`call`** -- gen_call to an EXISTING process (`04-messaging.md`).
  From the suspendable contexts (fiber, in-scheduler) it parks via
  native selective receive; from off-VM contexts (async, thread,
  `Node`) replies route through a channel-backed alias (`03` "Who may
  suspend" is authoritative).

Plus the specialist: **inline `apply`** -- run the callee on YOUR
process, your reductions, no hop at all. Opt-in per import site, with a
hard no-suspend contract (below).

## The cost ladder (honest numbers, honest defaults)

`eval`'s isolation is not free: per call it pays the resident-call hop
PLUS process spawn/teardown. The measured resident gen_call hop is
~90k instructions today; eval's floor sits above it (estimated 1.5-2.5x
until the eval bench pins it -- the bench ships with the eval increment
and its number goes in this doc, replacing the estimate). The ladder,
cheapest first:

- **Rung 1 -- `#[import(inline)]`:** ~a function call. For PURE,
  non-suspending hot functions (unit conversion, policy lookup).
  Ships together with its fault contract (below) -- never before.
- **Rung 2 -- served process + `call`:** no spawn per call. The right
  home for hot STATEFUL callees: run the logic as a long-lived process
  (either side of the boundary) and gen_call it.
- **Rung 0 -- `eval` (default):** crash-isolated, preemptible,
  spawn-per-call. Right for cold/occasional imports: config loads,
  setup paths, low-rate RPCs. The docs state the escalation rule
  plainly: an eval-backed import on a hot path is a smell; above
  the bench-pinned call-rate, move to Rung 1 or 2.
- **Rung 3 -- pooled eval helpers: RESERVED, not built.** A supervised
  warm-helper pool would collapse eval's spawn surcharge for the narrow
  band (hot + suspending + not-naturally-a-server) Rungs 1/2 miss.
  It waits for a consumer with evidence. (Note for the future
  implementer: the alias/monitor-pooling rejection in the process-row
  design does not forbid this -- that rejection is about reusing
  ALIASES, a correctness hazard; a helper-process pool mints a fresh
  alias per call.)

## The macro ladder

```rust
#[beam_module("Elixir.Skutter.Rules")]
mod rules {
    #[import]                                   // Rung 0: eval-backed
    fn corridor_policy(zone: u32) -> Result<Policy, RulesError>;

    #[import(inline)]                           // Rung 1: in-process apply
    fn speed_limit(class: RobotClass) -> u32;
}
// call site:
let policy = rules::corridor_policy(env, zone)?;
```

Under it: L0 is the raw verbs; L1 is a `call!`-style one-off macro; L2
is `#[beam_module]` (the workhorse above); L3 is the typed service
client -- `Request` + `ServiceClient` (`04-messaging.md`) -- for
protocol-shaped surfaces where the server may be Elixir, Erlang, or
Rust indistinguishably.

**The composite error is load-bearing.** An imported
`Result<T, E>`-returning function surfaces as
`Result<T, ImportError<E>>`, where `ImportError::{Business(E),
Eval(EvalError)}` keeps domain errors matchable while one `?`
propagates both (and `From<ImportError<_>> for ExitReason` makes `?`
the let-it-crash default in process bodies). A bare `Result` would
force choosing between hiding infrastructure failures and un-matching
domain ones.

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
   matchable, BEAM-shaped, surfaced as `ImportError::Eval`. (Precision
   matters here: the failure is `undef`, not `badfun`; `badfun` is
   reserved for stale captured fun VALUES, which the fun-handle path
   already reports faithfully.)

Default posture is WARN on a breaking reload -- refusing would diverge
from BEAM reload semantics and can brick a legitimate rolling deploy
where the caller updates in the same wave. A STRICT mode (config/CI
flag) refuses instead, for teams that want the gate.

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
