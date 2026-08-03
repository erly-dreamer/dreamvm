# Running-register storage tournament

- **Lever**: Replace the permanent 1,024-word process X home with a running
  register design that preserves exact BEAM statepoints.
- **Status**: Retained safe-Rust shadow comparison. No production emitter or
  runtime storage migration.
- **Decision**: Keep scheduler-local full X registers plus compact process
  spill as the provisional capability leader. Keep process-inline X registers
  as the hot-work counterfactual and the dirty cache as the memory-efficient
  challenger. Do not select production storage until the prerequisites below
  resolve dynamic frequency, pool concurrency, and exact backend roots.

## Question

Every current interpreter process starts with a 16-element `Vec<Term>`. On the
measured x86_64 host that is a 128-byte requested payload plus a known 24-byte
`Vec` owner. Native entry widens the same vector to 1,024 elements, or an
8,192-byte payload, and the process retains it after native return. RA-6 needs
to know whether running X registers should instead use:

1. a full 1,024-word scheduler-local bank with compact process spill;
2. eight words inline in every process with pooled overflow; or
3. a 16-word scheduler-local valid and dirty cache over compact process
   storage.

The comparison must retain VM identity, exact semantic actions and effects,
statepoint source and subsite, root contracts, exception outcomes, migration
publication, GC rewrite coherence, and an independent interpreter oracle. It
must not invent backend liveness, physical spills, stack maps, or dynamic
execution frequency.

## Comparison boundary

The `register-storage-tournament` feature enables a safe, shadow-only packet in
`dreamvm-jit-cranelift`. It consumes two existing authorities:

- `CompilerExecutionIr` supplies VM-neutral instruction sources, uses,
  definitions, actions, effects, statepoints, and unresolved proofs; and
- `JitCurrentNativeObservationPacket` supplies the exact selected definition,
  product, source identity, emitted memory work, publications, current layout,
  and unavailable backend facts.

Packet construction binds the execution overlay back to the exact
`DreamModule`. It rejects another module generation or function rather than
joining facts by MFA alone. The pool lease carries a nonzero VM domain, slot,
and generation. Cross-VM and stale leases fail, generation exhaustion retires
the slot before the old authority can be reused, and an unrepresentable slot
index fails before insertion.

The replay denominator is one static visit to every reachable IR node and
retained site in canonical source order. It is not one feasible dynamic CFG
path. Each reachable node's logical accesses occur before its source-matched
statepoints and native exit sites. Static work totals compare candidates on an
identical coverage pass; they do not estimate runtime frequency, branch
probability, or elapsed time.

Native exits are alternative branches. C applies full cache and owner
invalidation to a copied exit-fork state, counts the invalidation, and then
continues the canonical-success replay with the main cache unchanged. This
proves that no hot cache survives a taken exit without fabricating an exit on
the success path.

## Root and continuation rules

`LiveXPrefix` and `Exact` roots become exact dense masks. A
`BackendDataflow` root contract remains unavailable. The shadow uses the full
logical X and Y extents as its conservative fallback and records those words
separately from exact roots.

The compact X spill is the larger of:

- the highest exact X root needed by an entry, statepoint, or exit; and
- the full logical X extent when any retained boundary lacks an exact mask.

It is therefore sized from continuation and statepoint contracts, not the
function's maximum register alone. Y roots remain in process stack storage.

GC statepoints and statepoints with an exact heap effect can rewrite roots.
Call, opaque-runtime, and suspension sites are conservatively treated as able
to rewrite when the current facts cannot prove otherwise. At every such site,
the shadow deterministically changes each canonical root from the boundary
identity. This modeled rewrite work is separate from candidate
synchronization work and equal across candidates:

- A publishes selected X roots into the compact spill, rewrites canonical X
  and Y roots, then reloads X into the scheduler bank;
- B rewrites its canonical inline or overflow X storage and process Y storage;
  and
- C publishes dirty selected X roots, rewrites canonical pool and Y storage,
  invalidates cached X roots, and requires a later use to miss and reload.

The shared replay checksum fails if a candidate reads stale state. On
`jit_bitmatch:sum32/2`, X0 is defined before the offset-5 GC statepoint and
used after it. C records five reload misses caused by rewriting boundaries;
removing A's reload or C's invalidation breaks checksum conservation.
Conservation also compares all four logical X/Y access totals and every common
semantic boundary-shape field across candidates. Candidate-specific
synchronization, reload, and invalidation work remains free to differ.

## Real fixture coverage

All BEAM files are generated by the canonical fixture generator with the
`mise.toml`-pinned OTP 29.0.1 toolchain.

| Function | Reachable instructions | Actions | Effects | Statepoints | Logical X | Logical Y | Spill X |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `jit_bitmatch:sum32/2` | 10 | 14 | 10 | 5 | 3 | 0 | 3 |
| `lattice_loop:run/2` | 12 | 17 | 14 | 5 | 3 | 0 | 3 |
| `subsys_counters:add_loop/2` | 17 | 20 | 10 | 4 | 3 | 2 | 3 |
| `register_storage_pressure:over8/9` | 4 | 4 | 2 | 1 | 9 | 0 | 9 |
| `register_storage_pressure:over16/17` | 4 | 4 | 2 | 1 | 17 | 0 | 17 |

The pressure fixture closes a corpus gap. The prior committed fixtures reached
only X14. `over8/9` carries an exact `LiveXPrefix(9)` statepoint and exercises
B overflow. `over16/17` carries an exact `LiveXPrefix(17)` mask and exercises
both B overflow and C's direct cold path above its 16-word cache. Independent
interpreter calls return the exact 9-element and 17-element argument tuples
before and after packet construction.

The three control functions retain zero unresolved semantic outcomes. Their
complete `ExecutionAction` and sourced `SemanticEffect` sequences are copied
unchanged into the packet. No shadow policy reconstructs exceptions or actions
from emitted machine code.

## Static work evidence

The following values are one canonical static coverage pass. Hot and cold
loads and stores include statepoint synchronization and reload work in addition
to logical instruction accesses. B's inline values are process-resident rather
than scheduler-local.

| Function and candidate | Hot or inline loads/stores | Cold loads/stores | Cache hit/miss | Rewrite X/Y | Post-boundary reloads |
| --- | ---: | ---: | ---: | ---: | ---: |
| `sum32/2`, A | 32 / 19 | 14 / 23 | n/a | 12 / 0 | n/a |
| `sum32/2`, B | 9 / 5 | 0 / 0 | n/a | 12 / 0 | n/a |
| `sum32/2`, C | 14 / 12 | 7 / 5 | 2 / 7 | 12 / 0 | 5 |
| `run/2`, A | 38 / 22 | 16 / 27 | n/a | 14 / 0 | n/a |
| `run/2`, B | 11 / 6 | 0 / 0 | n/a | 14 / 0 | n/a |
| `run/2`, C | 17 / 14 | 8 / 6 | 3 / 8 | 14 / 0 | 6 |
| `add_loop/2`, A | 21 / 16 | 10 / 12 | n/a | 8 / 4 | n/a |
| `add_loop/2`, B | 9 / 6 | 0 / 0 | n/a | 8 / 4 | n/a |
| `add_loop/2`, C | 15 / 9 | 3 / 6 | 6 / 3 | 8 / 4 | 2 |

The table does not make B a universal winner. It demonstrates why B remains a
serious counterfactual for native-dense, low-X workloads. Its direct access
avoids A's publication copies and C's validity checks, but its inline payload
taxes every process, including processes that never enter native code.

The pressure rows expose the extent transitions:

| Function and candidate | Inline loads | Direct pooled loads | Cache tests/hits/misses | Cold loads/stores | Exit-fork invalidation |
| --- | ---: | ---: | ---: | ---: | ---: |
| `over8/9`, A | 0 | 0 | 0 / 0 / 0 | 18 / 10 | 0 |
| `over8/9`, B | 9 | 1 | 0 / 0 / 0 | 1 / 0 | 0 |
| `over8/9`, C | 0 | 0 | 10 / 1 / 9 | 9 / 1 | 9 words |
| `over16/17`, A | 0 | 0 | 0 / 0 / 0 | 34 / 18 | 0 |
| `over16/17`, B | 9 | 9 | 0 / 0 / 0 | 9 / 0 | 0 |
| `over16/17`, C | 0 | 1 | 17 / 1 / 16 | 17 / 1 | 16 words |

## Storage and density evidence

The model uses an explicit optional pool lease in every process. A and C
therefore charge 24 bytes for the candidate process seam. B charges 88 bytes,
including its 64-byte inline X payload and optional overflow lease. There is no
hidden sparse side table.

Those layouts have two deliberately different relationships to current
storage:

- `InterpreterOnlyShadow` is additive. The process still owns its current
  24-byte vector header and 16-word payload. Candidate process metadata and
  per-VM scheduler or pool controls are added for observation. This is the
  honest cost of landing only the shadow seam.
- `SelectedFunctionSuspendedReplacement` deletes the current X vector and
  replaces it with the candidate process layout plus the selected function's
  exact stopped spill. It is a target projection, not current implementation
  state. It becomes valid only when interpreter and native execution share the
  new running-state design and the old vector is deleted.

There is no zero-X claim for ordinary interpreter processes. Their broader
logical-X and suspension distribution is not yet observed. In particular, B
needs overflow for interpreted functions above X7 just as it does for the X9
and X17 fixture functions. The selected-function rows give that overflow a
real exact contract, while the interpreter-only rows keep the current 16-word
floor and mark the broader distribution unavailable.

The shadow pool has a direct exact-extent free head for each extent through
1,024 words. One local lookup is counted per acquisition. The 4,136-byte
per-VM control includes the `Vec<PoolSlot>` control and all free heads. Every
retained slot adds 40 bytes, including its payload `Vec` control and free-list
link. Payload words are counted separately. Slot-vector capacity slack,
payload-vector capacity slack, allocation headers, alignment, and resident
pages remain unavailable.

This free-head lookup is only a local safe-Rust mechanism proof. The per-VM
pool has no selected synchronization or cross-scheduler remote-release design,
so it is not an O(1) production hot-path claim. A scheduler-local pool with a
remote-return route is the leading prerequisite to compare against a
synchronized shared pool.

The following byte projections use `over16/17`, four schedulers per VM, and
one retained pool slot per selected suspended process. Candidate bytes include
the process layout, exact requested cold payload, retained slot metadata,
per-VM pool control, and scheduler-local layout. Additive-shadow effective
bytes include the current interpreter floor. Replacement effective bytes are
the candidate total after deleting the current vector.

| Relationship | Processes | Current X storage | A effective | B effective | C effective |
| --- | ---: | ---: | ---: | ---: | ---: |
| Interpreter-only plus additive shadow | 10,000 | 1,520,000 | 1,796,936 | 2,404,136 | 1,764,712 |
| Interpreter-only plus additive shadow | 100,000 | 15,200,000 | 17,636,936 | 24,004,136 | 17,604,712 |
| Selected-function suspended replacement | 10,000 | 82,160,000 | 2,036,936 | 2,004,136 | 2,004,712 |
| Selected-function suspended replacement | 100,000 | 821,600,000 | 20,036,936 | 20,004,136 | 20,004,712 |

The current columns include the known 24-byte `Vec<Term>` owner per process
and either the 128-byte initial payload or 8,192-byte widened payload. They
exclude the same allocator and residency quantities excluded from candidates.
Candidate storage realizes the replacement rows only after it replaces the
current owner and payload across both execution engines. These are layout
projections, not RSS measurements.

A owns 8,200 scheduler bytes, or 32,800 bytes for the modeled VM. C owns 144
bytes per scheduler, or 576 bytes per VM. B has no scheduler-local bank. At
selected-function X17 density, B and C nearly tie because B's larger inline
process layout replaces eight cold payload words. The additive
interpreter-only row sharply separates B's universal inline tax from A and C,
but it is not a final stopped-process density result.

## Adjudication

### A: provisional capability leader

A is the leading architecture to carry into the next RA-6 proof because it can
keep the full logical X namespace scheduler-hot, adds no per-access validity
test, and avoids B's universal eight-word process tax. The evidence does not
select its current shadow pool or claim a runtime win. Its static publication
and reload work is substantial, and its ability depends on exact masks and
dynamic boundary frequency.

Before production selection A requires:

1. a scheduler-local versus synchronized per-VM pool tournament, including
   remote release, migration, shutdown, stale generation, and memory density;
2. a run-lease protocol proving the scheduler bank has one owner and cannot
   survive unpublished migration, same-process re-entry, or VM teardown;
3. exact backend-dataflow and exit masks, or explicit conservative paths whose
   dynamic use is counted;
4. forced-GC and poisoned-root validation across calls, opaque runtime work,
   suspension, yield, deopt, error, exception, migration, and tracing takeover;
5. dynamic counters for logical register accesses, statepoint masks,
   synchronized and reloaded words, pool acquisition and release, and exit
   classes; and
6. a direct `gen_server` vertical with the independent interpreter oracle.

### B: retained counterfactual

B has the least modeled access work on the low-X controls and avoids a pool
entirely through X7. It remains valuable as a counterfactual and possible
native-dense specialization. It is not the universal leader because every
process pays 64 inline payload bytes and X9 immediately adds pool ownership.
An adaptive process layout could avoid that universal inline tax, but it would
introduce another ownership or lookup seam which needs its own tournament. It
would also need an explicit interpreter path for functions whose live X extent
exceeds the inline bank.

### C: retained challenger

C preserves A-like additive interpreter-only density and uses only 144
scheduler bytes, but the controls show validity tests on every cached load,
low hit rates in statepoint-dense functions, and real reload misses after
rewritten roots. It remains a challenger for workloads whose dynamic register
reuse is much higher than this static pass. Dynamic counters, not another
static argument, decide whether the cache tests and invalidations amortize.

## Explicitly unavailable

The packet names these gaps rather than treating them as zero:

- backend-dataflow root masks and native-exit root masks where absent;
- post-allocation physical spills, assignments, and stack maps;
- dynamic path and site frequency;
- allocator headers, alignment, vector capacity slack, and RSS;
- actual collector rewrite frequency and work;
- shared-pool synchronization and remote-release routing;
- the logical-X distribution of interpreter-only and ordinarily suspended
  processes; and
- the final continuation-storage candidate.

The shadow does not create `StatepointDescriptor`, `ExecutionState`, or
`NativeExitRecord`, migrate production register storage, alter the interpreter,
or emit a backend spill or stack map.

## Reproduce and validate

```console
cargo run -p dreamvm-jit-cranelift \
  --features register-storage-tournament \
  --example register_storage_tournament_packet
cargo test -p dreamvm-jit-cranelift \
  --features register-storage-tournament \
  --test register_storage_tournament
```

The focused suite also covers VM-domain rejection, cross-VM and stale leases,
exact-extent reuse, checked slot indices, terminal generation exhaustion,
dense sparse masks, source-ordered rewrite coherence, X9 and X17 pressure,
logical and boundary denominator drift, 10K and 100K density conservation, and
independent interpreter results.
