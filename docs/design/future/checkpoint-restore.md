# Checkpoint and restore research contract

## Status: Research

### Reopen trigger

Checkpoint/restore is a later-wave research program, not current implementation
work. It must not be presented as a VM feature or inferred from the BootImage
work: a BootImage contains pre-lowered code, while a checkpoint contains live
runtime and application state.

Reopen this program only when there is a concrete checkpoint-aware application,
an owner for its lifecycle hooks, stable executable/runtime-artifact
provenance, and an agreed host environment. The first goal is evidence about an
OS-level single-use restore, not a VM-native snapshot format.

## Experiment ladder

Use three distinct rungs:

1. Establish a native-only `Vm`-per-request cold and warm baseline that performs
   useful application work.
2. Measure CRIU and, where the host permits, Firecracker with an application
   explicitly designed for checkpoint quiescence and recovery.
3. Consider VM-native serialization only after the first two rungs establish a
   valuable workload and a stable restore lifecycle. A test-only snapshot
   mechanism must not precede the production contract.

CRIU captures a process tree, so the first experiment requires a dedicated
DREAM-owned runtime process. A borrowed Tokio runtime or several unrelated VMs
inside one host process is outside the initial boundary. Firecracker captures a
guest, but the host must still recreate or reconnect TAP, block, vsock, and
other external configuration; guest capture does not provide application
consistency by itself.

## Required lifecycle

Checkpointing is not shutdown and cannot reuse today's narrow scheduler
quiesce verb without a broader contract. The observable lifecycle is:

```text
ready
  -> draining and not-ready
  -> application preparing
  -> VM quiescing
  -> checkpoint-ready
  -> restore
  -> VM foundations recovering
  -> application recovering
  -> ready
```

One exclusive checkpoint lease owns the transition. Every attempt has a
checkpoint ID, and every restored process/guest has a distinct restore-instance
ID. Prepare, abort, and post-restore hooks are bounded and idempotent. A failed
prepare rolls back completed hooks in reverse order. Restore recovery proceeds
foundations first and application dependents afterward. No callback runs while
a VM registry, scheduler, resource, or application lock is held.

The VM-quiescing barrier must close new public admission and settle scheduler
work, future timers, idle runtime services, distribution/socket/port readers,
native async homes, signal and delivery inboxes, and application producers that
do not appear in one scheduler queue. Shutdown and the current narrow host-
operation quiesce are not evidence that this broader barrier has completed.

Timeout, rejection, partial rollback, or failed recovery leaves the instance
failed closed and not ready. Readiness is restored only after VM foundations
and application hooks report success.

This is a new opt-in lifecycle contract. OTP's termination-oriented
`application:prep_stop/1` is not a checkpoint preparation hook and must not be
overloaded to become one.

## Lineage policy

The experiment must declare either `single_move` or `multi_clone`; it may not
accidentally behave as both. Start with `single_move`:

- an external lineage token authorizes one restore;
- consuming the image invalidates that token;
- the source instance is not resumed after checkpoint; and
- node, lease, and application incarnation advance on restore.

Multiple clones are deferred until the design has an explicit remapping and
incarnation regime for node identity, entropy, persistent connections, leases,
ports, references, and application data. Copy-on-write memory alone does not
make cloned distributed actors safe.

## State and resource policy

The audit must account explicitly for:

- monotonic and system clocks, timers, time warp, and elapsed deadlines;
- entropy pools, unique IDs, references, node creation/incarnation, and
  cryptographic session state;
- distribution sockets, EPMD registration, peer relationships, reconnect
  policy, and duplicate node-name exclusion;
- Tokio reactors, timers, tasks, blocking work, and outstanding native futures;
- listeners, established sockets, files, child processes, devices, signals,
  memory mappings, and host credentials;
- native resources and callbacks, database pools, transactions, queues,
  consumer leases, and readiness endpoints; and
- executable, runtime archive, BootImage, AOT/JIT, OTP, CPU, kernel, and host
  provenance.

Every checkpoint-visible native resource type needs exact type identity, VM
affinity, enumeration, clone-safety classification, and bounded prepare,
abort, and restore callbacks. Its declared policy is one of:

- `PreserveOsImage`: the OS or guest image preserves the underlying state and
  the resource validates it after restore;
- `Recreate`: close or detach before checkpoint and recreate after restore;
- `DrainClose`: drain useful work and remain closed after restore;
- `ApplicationManaged`: an application hook owns the complete transition; or
- `Reject`: a live instance makes checkpoint preparation fail.

`Reject` is the default for an unknown resource. Arbitrary native stacks,
outstanding native futures, and opaque NIF resources are rejected until their
owners provide a policy.

The conservative initial state contract is:

- process heaps, mailboxes, links, monitors, and ETS may remain in the OS image
  only with exact executable/source provenance;
- every timer class has an explicit restore rule rather than inheriting a
  frozen clock accidentally;
- JIT/AOT addresses and publications are revalidated or rebound from durable
  identity;
- immutable files are verified by identity; listeners and distribution are
  recreated; TLS sessions, established client/server sessions, pools, and
  watchers reconnect or fail closed;
- child-process trees are checkpointed as one declared tree or rejected; and
- no external lease is assumed valid merely because its local memory survived.

## Experiment contract

Compare cold start, warm start, CRIU restore, and Firecracker restore on the
same useful request. Record:

- freeze and image-creation time;
- restore-to-runtime-ready, restore-to-application-ready, and
  restore-to-first-successful-request;
- first-request median and tail latency, steady throughput, and reconnect time;
- image size, executable/artifact digests, page faults, RSS, and copy-on-write
  growth;
- failure and rollback behavior for every lifecycle stage; and
- declared lineage, kernel, CPU, filesystem, network, and device provenance.

Correctness comes before the latency result. Differential scenarios must cover
timer order and expiry, mailbox ordering, links and monitors, port behavior,
distribution reconnection and duplicate-name rejection, resource callbacks,
listener recreation, stale leases, and failed prepare/restore. Compare
observable BEAM behavior with the pinned OTP release where the same scenario is
portable.

## Staged research sequence

1. Prove the native-only useful-request baseline.
2. Implement only the lifecycle and resource audit, with no snapshot mechanism.
3. Checkpoint a dedicated DREAM runtime under CRIU with no external resources.
4. Add kernel/stdlib boot, timers, mailboxes, and failure injection.
5. Add a checkpoint-aware application that recreates one listener and one
   synthetic external lease.
6. Run a single-use Firecracker experiment with a small guest agent and exact
   host-device setup.
7. Test the supported kernel, libc, filesystem, clock, CPU, and device matrix.
8. Decide whether distribution reconnects as a fresh incarnation and compare
   that behavior with OTP; do not preserve a live peer relationship by claim.
9. Study multi-clone only after single-use lineage is robust.
10. Design native serialization only if the measured benefit and consumers
    justify owning a second artifact and compatibility boundary.

The experiment is successful if it produces reliable evidence and a precise
resource/lifecycle inventory. A negative latency or operability result is a
valid outcome; it must not be converted into a test-only VM snapshot project.
