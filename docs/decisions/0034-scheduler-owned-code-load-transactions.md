# 0034: Scheduler-owned code-load transactions

Status: Accepted (module-miss path implemented; remaining authorities listed below)
Date: 2026-07-15

Amended 2026-08-08 by ADR 0042: native lifetime authority begins only after
the complete transaction below. A durable committed-generation seal is
created after commit, dispatch registration, module-generation increment, and
code-cache epoch bump all succeed. A later native publisher must consume a
one-shot binding open minted from that seal; a candidate identity or raw source
digest cannot substitute for it. This amendment selects the future handoff and
does not claim that the seal or binding-open types are implemented.

Relates to: ADR 0010 (runtime code paths), ADR 0014 (shared state across
scheduler siblings), and ADR 0008 (OTP differential testing).

## Context

Loading a BEAM module is not one registry write. The runtime must resolve and
decode code, stage a generation, possibly run `on_load`, and publish the result
to both the code server and scheduler dispatch. Callers may reach the same
missing module from different scheduler threads.

The older scheduler path performed that work while holding code-server and
code-path locks, then recursively called `run_one` until an `on_load` process
finished or a slot counter expired. That made receive, timers, traps, and I/O
inside a hook depend on a nested scheduler loop. It also left no identity that
could distinguish a late hook result from a newer candidate for the same
module.

## Decision

Scheduler-triggered loading uses one VM-wide flight per module. The flight
records an opaque flight identity, parked callers, and, while a hook is active,
the code server's non-cloneable staged-candidate token. A caller joins the
existing flight instead of starting another load. An `on_load` process that
tries to join its own module's flight receives a deadlock failure rather than
parking forever.

The flight mutex is only a rendezvous. It is never held during code-path I/O,
BEAM parsing or lowering, hook execution, waiting, or code publication. A load
leader takes a short code-path snapshot, then sends resolution, file or archive
I/O, parsing, and lowering to a blocking worker. The worker returns a typed
completion carrying the module and flight identities. Staging and every later
transition happen on a scheduler thread at a slot boundary. Worker panics are
contained and returned as typed failures, so a worker cannot strand a flight or
its callers while the scheduler set is running. VM shutdown may discard an
unconsumed completion together with the schedulers and callers it belonged to.

A candidate with `on_load` stays in the code server's pending slot and outside
scheduler dispatch. A first-load caller parks. An upgrade leaves the previous
current generation callable while the candidate is pending. The hook is an
ordinary scheduled process, so it may receive messages, use timers, trap, or
perform I/O without re-entering the scheduler. Only a normal top-level return
whose value is exactly the atom `ok` commits. Every other return, exception, or
exit aborts the candidate. Strict native-import policy is checked before the
hook starts, so a candidate already known to be unpublishable cannot perform
hook side effects. Commit checks it again because policy or registrations may
change while the hook runs.

Completion is bound to both the flight identity and staged token. The flight
remains present through finalization, so a newer flight cannot begin between a
hook result and its commit or abort. A late completion cannot affect a newer
candidate.

Successful publication takes the locks in the established order:

```text
code_server -> modules
```

The candidate is validated before that critical section. The code-server lock
is then retained from commit through dispatch registration, the
module-generation increment, and the code-cache epoch bump. The code server's
NIF-interception bookkeeping runs during commit before the dispatch lock is
acquired; it therefore cannot re-enter while both locks are held. Readers see
either the old generation or the new one: code-server readers remain blocked
until scheduler dispatch is published.

Only after the module-generation increment and code-cache epoch bump complete
may the scheduler transaction expose a durable committed-generation seal. The
seal is VM-local and fresh for every successful transaction, including two
loads of identical bytes. A native publication request later consumes a
non-cloneable, one-shot binding open minted for that exact sealed current or
old generation. Its final consumption revalidates generation and lifecycle,
so compilation can remain outside the locks without allowing a late result to
publish over replacement or purge. ADR 0042 owns the complete text, product,
binding, fallback, and evidence contract.

An immediate compatibility loader may finish while a coordinated worker is
preparing the same module. The scheduler rechecks current code before staging;
if a generation is now current, it publishes that generation and completes the
flight successfully. A compatibility loader's pending candidate without a
current generation is different: its hook ownership cannot safely be guessed,
so the coordinated flight fails loud as an authority conflict. Migrating the
remaining loader authorities removes that temporary overlap.

The first implementation routes interpreter `ModuleNotLoaded` results through
this coordinator. Its parked callers resume at the original call instruction
with a typed load completion; `nofile`, source-read, parse, and lowering
failures preserve the existing catchable `undef` behavior. `CodePath` resolves
the filename and bytes together and distinguishes a clean miss from a typed
filesystem, `.ez`, primary-archive, or embedded-archive failure. The
coordinator keeps that diagnostic distinction internally; explicit OTP-facing
`code` operations still normalize source miss and read failure where OTP's
public contract specifies `nofile` or `error`.

## Transitional authorities

The following paths still use the immediate compatibility loader and are not
yet covered by the single-flight guarantee:

- external-fun decoding in the scheduler;
- the host-apply trampoline;
- spawn-intent resolution;
- explicit interpreter `code:*` operations and raw loader BIFs;
- low-level `Vm` and erly-host loading entry points.

Each path should move only when it can preserve its existing error contract and
retry point. Once all scheduler autoload sites use the coordinator, remove the
legacy synchronous `ensure_module_loaded` hook runner and its recursive
100,000-slot loop. Explicit code-management operations may retain a separate
transaction entry point, but they must reuse the same staging, identity, and
publication rules rather than finalize candidates by module name.

## Consequences

- Concurrent misses for one module perform one load and one hook execution.
- Sibling schedulers share the same flight and wake their locally owned callers
  through the ordinary cross-scheduler routing seam.
- Pending first loads are not callable, while an upgrade's current generation
  remains available.
- Hooks use ordinary scheduler capabilities and have no synthetic slot limit.
- The coordinator adds a small completion rendezvous for parked callers; exit
  cleanup removes callers that die before the flight finishes.
- The module-miss path performs code-path I/O, decoding, and lowering away from
  scheduler threads. It holds no code-server or code-path lock across that
  work, hook execution, or waits.
- The transitional list is a real removal queue. Until it is empty, direct
  compatibility loaders can still race with coordinated module misses, so the
  coordinator defensively publishes only `lookup_current`, never a pending
  candidate.
