# dreamvm-bif-pg

Layer: 8.

## Ownership and current surface

This crate registers the ordinary lexical `pg` providers for `join/3`,
`leave/3`, `monitor_scope/1`, `monitor/2`, `demonitor/2`, `get_members/2`,
`get_local_members/2`, and `which_groups/1` through `#[bif]`. OTP's loaded
`pg.beam` remains responsible for convenience wrappers. There is no owning
`Term` dispatch table or alternate crate composition.

The registered scope also accepts the local `'$gen_call'` subscription and
unsubscription forms (`{subscribe, scope}`, `{subscribe, {group, Group}}`, and
`{unsubscribe, Ref}`) used by `Fiber::pg_monitor` and OTP `pg`. It uses the same
`PgHost` snapshot and direct subscriber monitor as the lexical providers, then
routes membership deltas through the existing host event path.

A distributed VM installs one `SelectedPgService` through its single-assignment
`VmServices` slot after the final node identity is established. The service
retains the real supervised `PgHostHandle`, its exact identity domain, and the
membership-event FIFO. An atomic event-availability probe lets scheduler slot
drains skip acquiring the service mutex while both the host queue and local
retry buffer are empty. Providers borrow the installed VM service. Without a
host they return `NotHandled` before reading arguments, leaving the bytecode
implementation authoritative on standalone VMs.

The process request retains an arbitrary group argument under the complete
running root inventory. The host operation starts only after the caller's
trap is durable. Canonical detached source conversion supplies the host's ETF
group key; the resume recipe constructs the result in the destination resident.
Host waits park only the caller and do not block a scheduler thread. Completed
host results retain their original ETF source and exact VM domain through
recipe compilation and destination allocation refusal. Retry reconstructs only
the completed result, never join, subscription or unsubscribe side effects.
Invariant, identity and atom-admission failures remain typed failure terminals.
Resource and identity authority stays with the existing process and host owners.

Join and leave validate local PIDs against the host's VM identity domain in
source order. Membership reads observe the host's merged local and peer
overlay. Membership notifications retain FIFO order across publication retry.
Demonitor finishes unsubscribe and removes queued notifications for its exact
reference before publishing `ok`. Process exit reports subscriber death before
member death to the same host.

## Boundaries

Distribution framing belongs to `dreamvm-distribution`; process lifecycle and
root inventories belong to the process/interpreter/scheduler stack. The host
runtime owns scope processes, membership state, subscriber cleanup and peer
contributions. This adapter does not add another membership registry or cache.
The retired struct-dispatch implementations, conversion helpers and their
owning-representation tests are deleted. ADR 0003's historical stateful-dispatch
exemption does not introduce an alternate current producer.

Every group term supported by canonical ETF conversion is admitted. Reads
return an empty list for residual nonrepresentable group values; mutation
requests reject those values. There is no graph-size or depth policy in this
adapter's result recipe limits.

## Evidence

The committed `tests/oracles/pg_oracle.toml` remains input to the pinned OTP
oracle generator; the deleted raw-dispatch test is not current runtime
evidence.

The maintained fixed-work host-runtime consumer sends real join/leave batches
through `PgHostHandle`, the installed `SelectedPgService`, scheduler
notification delivery, and a Fiber's ordinary `recv`/PG classification path.
Empty-batch controls assert the host's no-notification behavior. Scheduler and
Fiber are test/benchmark-only dependencies. The owner-side
`selected-pg-fiber-tail-consumer` feature enables this consumer and its bench;
it does not select a runtime algorithm. PG member-list decoding in
`dreamvm-messaging` uses the same-backing tail cursor as its single
implementation. The fixed-work bench covers one member over 256 cycles, 64
members over 16 cycles, and 1,024 or 4,096 members over one cycle. Each event
checks the exact ordered PID list and group; the 64-member classifier control
also checks that one-unit resumes add at most one PID before yielding. The
bench count tuple is a fixed-work receipt, not a payload hash. This consumer
changes no PG API or membership semantics.

Current runtime evidence is the existing real-BEAM CLI differential
`dream_pg_demonitor_flush_diff`, real host-runtime subscriber/member lifecycle
cases, node `pg_host_wiring` and `pg_cross_node_convergence`, and acceptance
`pg_cross_node_multiscope_diff`. The cross-node DREAM-to-C-BEAM convergence
oracle remains an evidence gap; the transport uses the ordinary prepared
registered-name FIFO rather than a separate PG send authority.

## OTP authority

Pinned `lib/kernel/src/pg.erl` declares `group() :: term()`, validates local
membership through `ensure_local/1`, and keeps join/leave local to the scope
process. Membership reads catch missing-table `badarg`; `which_groups/1`
retains its atom guard. OTP 29 demonitor unsubscribes and flushes notifications
before returning `ok`. The existing pinned oracle and real bytecode
comparisons remain the behavioral authority.

## Dependencies

Lexical registration uses `dreamvm-bif-macro` and `dreamvm-bif-traits`.
`dreamvm-process`, `dreamvm-term`, `dreamvm-error`, `dreamvm-etf`, and
`dreamvm-resources` supply the current request, identity, resume, canonical
conversion and installed-service boundaries. `dreamvm-host-runtime` supplies
the supervised host. `erly-etf` and `erly-symbols` supply the protocol identities and terms.

## Runtime stance

Async-permitted at layer 8. No synchronous runtime bridge, process-resident
term adapter, or executable native-code entry is part of this crate.
