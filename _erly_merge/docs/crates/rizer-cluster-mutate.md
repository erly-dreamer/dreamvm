# rizer-cluster-mutate

Status: anticipated
Release: v0.1
Layer: 6 (see xtask layer map; depends on `rizer-symbols`,
`rizer-etf`, `rizer-rpc`, `rizer-erldist`)

This is a **stub** scope doc: enough shape to anchor design
conversations and signal intent, not a full design contract.
The v0.1 surface will be nailed down before implementation
starts; until then, the entries below are sketches, not
commitments. The surface is sized against the tool-builder
test (see `docs/stewardship/scope-and-completeness.md`), not
against any specific internal consumer.

## What this crate is

The mutating sibling of `rizer-cluster`. Where `rizer-cluster`
is the read-only typed BIF-wrapper toolkit for cluster
introspection (`process_info`, `which_applications`, `ets:info`,
`system_info`, ...), `rizer-cluster-mutate` covers the mutating
operations: `erlang:exit/2`, `erlang:suspend_process/1`,
`erlang:resume_process/1`, `code:purge/1`, `code:soft_purge/1`,
`application:start/1`, `application:stop/1`, `erlang:process_flag/2`,
`erlang:register/2`, `erlang:unregister/1`. Same
`(PendingId, DistMessage, ReplyParser)` triple shape as the
read-only sibling; same `Session` ergonomics layer; same trust
posture (cookie-authenticated peer at the dist layer).

The split from `rizer-cluster` is a separation-of-concerns scope
cut, not a deferral. Tools reaching for a read-only
introspection toolkit should not have mutation primitives in the
same surface as a side-channel of trust; mixing them invites the
"I imported the introspection crate, why is `exit/2` in scope"
class of footgun. A long-running Rust-side service that needs to
mutate cluster state -- a deployment controller staging a
rolling restart, a partition-aware cache eviction service
poking processes during failover, a code-load-coordination
service that purges old module versions in lockstep across
peers -- reaches for `rizer-cluster-mutate`. Tools that only
read reach for `rizer-cluster` and never see the mutation
surface.

The crate stays sans-io and adapter-agnostic for the same
reasons `rizer-cluster` does: consumers thread the
`DistMessage` through whichever `rizer-erldist` adapter they
have. No transport, no runtime, no state beyond what each
`rpc:call` carries.

Reference: `~/github/erlang/otp/lib/kernel/src/erlang.erl`
(exit, suspend_process, resume_process, process_flag, register,
unregister), `~/github/erlang/otp/lib/kernel/src/code.erl`
(purge, soft_purge), `~/github/erlang/otp/lib/kernel/src/application.erl`
(start, stop). Each BIF gets its wire shape verified against
the OTP source before the v0.1 surface is finalized.

## Scope

Submodule structure mirrors `rizer-cluster`:

- `process` -- per-process mutations: `exit(Pid, Reason)`,
  `suspend(Pid)`, `resume(Pid)`. Verified against
  `erlang.erl` exit/2 and suspend_process/1 specs.
- `code` -- module-table mutations: `purge(Module)`,
  `soft_purge(Module)`. Verified against `code.erl`. The HCR-
  safety / hot-code-load lattice is out of scope here; this
  crate exposes the primitives, the safety analysis lives in
  `rizer-hcr-safety`.
- `app` -- application lifecycle: `start(App)`, `stop(App)`.
  Verified against `application.erl`. The richer
  `application:start/2` (with `Type` and `permanent | transient
  | temporary`) is a v0.1 candidate; the surface is small
  enough to ship full.
- `name` -- name-registration mutations: `register(Name, Pid)`,
  `unregister(Name)`. Verified against `erlang.erl`. The
  `global` and `pg` registries are separate concerns
  (`rizer-global` already ships read-side; the mutation side
  earns a sibling pair when a consumer surfaces).
- `flag` -- per-process flag mutations: `set_flag(Pid, Flag,
  Value)`. The flag enum is small (`trap_exit`, `priority`,
  `min_heap_size`, ...) and finite per `erlang.erl`. Per-flag
  typed value shapes mirror the introspection side's
  `ProcessInfo` field types.

Per-verb sketches (the names; argument and reply types get
nailed down at scope-doc finalization):

- `process::exit(rpc, pid, reason) -> (PendingId, DistMessage, ReplyParser<()>)`
- `process::suspend(rpc, pid) -> (...)`
- `process::resume(rpc, pid) -> (...)`
- `code::purge(rpc, module) -> (..., ReplyParser<bool>)`
- `code::soft_purge(rpc, module) -> (..., ReplyParser<bool>)`
- `app::start(rpc, app) -> (..., ReplyParser<Result<(), AppStartError>>)`
- `app::stop(rpc, app) -> (..., ReplyParser<Result<(), AppStopError>>)`
- `name::register(rpc, name, pid) -> (..., ReplyParser<bool>)`
- `name::unregister(rpc, name) -> (..., ReplyParser<bool>)`
- `flag::set_flag(rpc, pid, flag, value) -> (..., ReplyParser<FlagPriorReturn>)`

Each verb's reply parser surfaces `{badrpc, _}` and OTP error
tuples as typed `MutateError` variants -- `NoSuchProcess`,
`NoSuchModule`, `NoSuchApplication`, `AlreadyStarted`,
`AlreadyRegistered`, etc. -- per the OTP source's documented
return shapes.

`Session` ergonomics layer mirrors `rizer-cluster`: one method
per submodule verb, collapsing the build / send / poll / parse
dance into a single call. Re-exports `Adapter` from
`rizer-erldist`. No new I/O surface added at this tier.

## Out of scope

### Out of domain

- **Read-only introspection.** That is `rizer-cluster`. The
  split is the whole point.
- **Arbitrary code injection / loading.** Loading a module's
  bytecode onto the peer (`code:load_binary/3`, `code:load_file/1`)
  is HCR-safety territory. The mutation primitives in this
  crate operate on modules already in the peer's code path;
  the act of *putting* a module there is a different concern
  with its own safety analysis (`rizer-hcr-safety`,
  eventually `rizer-rollout`).
- **Distributed locks / coordination primitives.** Mutating
  cluster state across N peers safely requires coordination
  (consensus, leases, fencing tokens) that is a separate
  concern. This crate provides the single-peer primitives;
  multi-peer fan-out lives in `rizer-cluster-fanout` with the
  caller's own coordination policy.
- **Salsa, async runtimes, logging.** Same stance as
  `rizer-cluster`. Sans-io per ADR 0002.

### Deferred (with engineering reason)

To be enumerated at scope-doc finalization. Candidates include
the full vs minimal mutation surface tradeoff (does v0.1 cover
every documented mutating BIF, or the curated subset above);
the answer depends on which subset surfaces real consumer
demand first.

## Definition of done

Not enumerated at stub level. The full DoD lands when scope-doc
finalization picks the v0.1 surface and the implementation
chunk is queued.

## Trust model

Cookie-authenticated peer at the dist layer, same as
`rizer-cluster`. Mutation operations have higher blast radius
than introspection (exit/2 can kill a process; application:stop
can take down a subtree; code:purge can stop a running fun),
but the trust-tier discipline does not change: the consumer
owns the authorization decision. A consumer that needs
capability-based gating between "read this cluster" and
"mutate this cluster" reaches for `rizer-authorization` when
it lands (see roadmap, *Future foundation work (post-buildout)*).

Same-access caveat per `stewardship/trust-model.md`: a user
attacking themselves (their own cookie, their own configured
peer) is out of scope.

## Performance budget

Not benchmarked at stub level. The mutation path is the same
RPC round-trip shape as introspection; per-call overhead is
dominated by the underlying dist round trip. Hot-loop usage
is unlikely (mutations are by definition one-shot operations,
not polling loops); "don't be embarrassing" is the bar.

## Test strategy

Same shape as `rizer-cluster`:

- **Unit tests** per submodule, per verb: hand-construct the
  reply Term that OTP would emit, feed through the parser,
  assert the typed result. Per `MutateError` variant: hand-
  construct a malformed or error reply, assert the specific
  error.
- **Real-OTP integration test** (`tests/realotp.rs`,
  `#[ignore]`-gated). Spins up `epmd` + an OTP node, performs
  every v0.1 mutating verb against it, asserts the post-
  mutation state via a follow-up `rizer-cluster` introspection
  call (e.g. `exit(Pid, kill)` followed by
  `process::is_alive(Pid)` returning false). The mutate +
  read pairing is the natural integration shape.
- **No oracle file at this layer.** The wire-format truth
  lives in `rizer-rpc` / `rizer-erldist`; the integration test
  is the live differential for the mutation surface.

## Runtime stance

Sans-io per ADR 0002. Pure data + parsers.
`Send + Sync + 'static`. Std-only at the public surface plus
`rizer-symbols`, `rizer-etf`, `rizer-rpc`, `rizer-erldist`.

## Notes on shape

- **Mirrors `rizer-cluster`'s sans-io single-adapter shape.**
  Same `(PendingId, DistMessage, ReplyParser)` triple, same
  `Session` ergonomics layer, same `Adapter` trait re-export
  from `rizer-erldist`. Consumers using both crates against
  the same connection do not see two different APIs.
- **Separation from `rizer-cluster` is deliberate.** The
  trust-tier separation (introspection vs mutation) is the
  load-bearing reason for the split. A future
  `rizer-authorization` crate gates tier-2+ operations across
  the toolbox; `rizer-cluster-mutate` is one of its primary
  subjects.
- **No companion library required for v0.1.** The mutation
  BIFs are stock OTP; no `rizer_companion` peer-side helper is
  needed for the curated v0.1 surface. If a future verb
  requires peer-side composition (e.g. atomic "suspend then
  set flag then resume"), the companion library is the
  natural home, same as `ets::first_keys` and
  `rizer-anchor`.

## Open questions

These get answered at scope-doc finalization:

1. **Full vs curated v0.1 mutation surface.** Ship every
   documented mutating BIF in the five submodules, or curate
   to the subset that the first consumer demands? The
   tool-builder test pulls toward "ship the full set"; the
   simplicity discipline pulls toward "ship what is forced."
   The answer depends on which mutation-shaped consumer
   surfaces first.
2. **`process_flag` flag set.** OTP's per-process flag set is
   finite but spans behavioural axes (`trap_exit`, `priority`,
   `save_calls`, `sensitive`, `monitor_nodes`) and resource
   axes (`min_heap_size`, `min_bin_vheap_size`,
   `max_heap_size`). The typed flag enum may want to split
   along that axis or stay flat; decide at finalization.
3. **Application start type.** `application:start/2` takes a
   `Type` argument (`permanent | transient | temporary`)
   that determines what happens to the supervision tree on
   application crash. The typed surface either exposes the
   axis (`app::start_with_type(rpc, app, type)`) or picks a
   default; pick at finalization.
4. **Relationship to `rizer-authorization`.** The two crates
   are co-designed: this crate's verbs are subjects of the
   other's tier-2+ gating. The seam (does the gate live on
   the Session method, on the underlying verb, or on a
   wrapping `AuthorizedSession`?) gets nailed down when both
   scope docs are finalized together.
