# Trust and isolation boundaries

DREAM gives you several things called isolation, and they protect against
different problems. A process is isolated from its neighbours' bugs. A VM is
isolated from another VM's state. Neither is isolated from a hostile tenant.

This page says which boundary does what, so an evaluation can tell the
guarantees apart.

## What DREAM assumes about the code it runs

DREAM is built for applications that run code their operator chose. Your BEAM
modules, your Rust crates, your dependencies. Within that assumption, every
layer validates the input it owns, so malformed data fails predictably instead
of corrupting the runtime.

That assumption is what "trusted" means here. It is about provenance, not
quality: your own code can be buggy, and the isolation below is exactly what
contains that. What DREAM does not assume is that it can safely execute code
supplied by someone actively trying to break out.

## Process isolation contains bugs

A process cannot reach another process's memory, so a crash, a panic, or a
corrupt data structure stays where it happened. A supervisor restarts the
process and the rest of the system continues.

This is a correctness boundary and it is strong. Valid bytecode must not cause
undefined behaviour, corrupt another process, or leave the interpreter in an
invalid state. Erlang exceptions and process exits are ordinary outcomes; a
host panic is a bug.

What it does not do is ration resources. Queue and memory backstops give
defined failure modes rather than quotas, so a process can still consume enough
memory or scheduler time to hurt its neighbours. Against your own runaway loop
that is a useful failure mode. Against a tenant trying to starve others it is
not a defence.

## VM separation is namespacing

Several VMs can run in one OS process with independent state, lifecycle, and
namespaces. That composes applications and makes tests hermetic.

They still share one address space and one process's authority. A memory-safety
failure, an exhausted heap, or a fatal signal takes all of them together. VM
separation is a structuring tool; the boundary it gives you is namespacing, not
containment.

## Distribution trusts the cluster

A node that knows the cookie is a full participant. DREAM validates framing,
atom-cache references, ETF payloads, and protocol state, so malformed traffic
closes the connection rather than being half-interpreted. But an authenticated
peer can execute operations with broad authority.

The cookie is authentication, not authorization. There is no capability system
underneath it: any peer that connects can do what any peer can do. TLS protects
the connection in transit and does nothing about a compromised peer at the
other end.

In practice that means a DREAM cluster belongs on a network you control, with
peers you administer. Exposing distribution to untrusted networks is not a
configuration you can harden with a stronger cookie.

## Native Rust runs with full process authority

A native Rust crate is compiled into the executable and runs with the authority
of the OS process. The safe-Rust default and DREAM's validation protect against
accidents rather than intent; a native crate that wants to read your filesystem
can.

That places native crates at the same trust level as any other dependency in
your binary. Review them the way you review Cargo dependencies, because that is
what they are.

For Rustler crates, `erlang:load_nif/2` interception activates only compiled-in
Rust code bound to the exact loaded BEAM module generation, and DREAM never
dynamically loads `.so` files in production. Likewise, BEAM compiler `Type`
chunks are treated purely as optimization hints and never elide runtime
memory-safety or bounds checks.

## In-process capability-gated isolates (`ScriptSandbox` and `SandboxedIsolate`)

For multi-tenant or untrusted BEAM bytecode inside a host Rust process,
[`ScriptSandbox`](../guides/script-sandbox.md) provides a synchronous,
Tokio-free rule evaluator over `beam-core`, while `dreamvm::sandbox::SnapshotVm`
can launch multi-process `VmProfile::SandboxedIsolate` instances from a shared
read-only `PrevalidatedBootImage`. Each isolate runs on safe-Rust runtime
primitives with private state and explicit limits:

- **Monotonic capability rings (`SandboxSurface`):** Five capability rings
  (`PureScript`, `SupervisedActors`, `StatefulIsolate`, `VirtualNode`,
  `TrustedNode`) plus a per-VM BIF visibility mask and `AllowedModules`
  filter restrict BIF dispatch, process creation, messaging, ETS, and host I/O
  across interpreter, `apply`, `fun` capture, and JIT/AOT paths.
- **Memory and atom bounds:** `IsolateMemoryQuota` bounds heap, off-heap
  binaries, ETS tables and bytes, live processes, and mailbox depth without
  aborting the host process, while `IsolateAtomDeltaPolicy` partitions the
  shared frozen base atoms (`FrozenAtomBase`) from a capped per-isolate dynamic
  atom delta.
- **CPU fuel bounds:** `ScriptSandbox::eval_call`, `IsolateFuelBudget`, and
  `IsolateSchedulerPool` preempt isolate execution cleanly at reduction
  boundaries (`ScriptEvalError::FuelExhausted` / `IsolateOutcome::FuelExhausted`).
- **Default-deny I/O and audited capabilities:** `VirtualIoRealm` blocks host
  filesystem access, network sockets, OS subprocess ports, and dynamic NIF
  loading by default, granting only explicit `VfsProvider`, `SocketProvider`,
  `PortCapability`, `ClockEntropyProvider`, and `CodeLoadPolicy` capabilities
  and recording structured events to an `AuditSink`.
- **By-value isolate communication:** `IsolateBridge` exchanges terms strictly
  by value between `IsolateEndpoint` handles under a byte cap, resolving private
  delta atoms by UTF-8 name at the receiver.

## Hardware and OS boundaries

In-process isolates contain validated BEAM bytecode within an explicit memory,
atom, CPU fuel, and I/O policy, and DREAM rejects dynamic C `.so` loading
(`dlopen`). They do not defend against hostile native Rust dependencies linked
into the same binary, hardware CPU side-channels, or OS-level resource exhaustion
outside the VM allocator.

When workloads include untrusted native code, third-party C libraries, or hard
kernel/memory-isolation requirements, run them in separate OS processes under
explicit OS sandbox controls (containers, cgroups, namespaces, or seccomp). See
[known limitations](../reference/known-limitations.md) for current platform
boundaries.

## Related

- [Distributed clusters](../guides/distributed-clusters.md) covers cookies,
  EPMD, and cluster setup.
- [Ownership and lifetime](ownership-and-lifetime.md) explains what multiple
  VMs in one process do share.
- [Run untrusted BEAM scripts in `ScriptSandbox`](../guides/script-sandbox.md)
  walks through configuring capability, fuel, atom, and memory limits.
