# Trust and isolation boundaries

DREAM provides several forms of isolation, and each protects against a
different kind of failure. A process is isolated from its neighbours' bugs. A
VM is isolated from another VM's state. An in-process script sandbox bounds
BEAM bytecode capabilities and resource quotas, while hostile native code still
requires an OS boundary.

## Summary of boundaries

| Boundary | Protects against | Does not protect against |
| --- | --- | --- |
| **Process isolation** | Panics, exceptions, and corrupted local state spreading between actors | Runaway memory or CPU consumption by trusted actors without quotas |
| **Multiple VMs in one process** | Namespace, registry, and lifecycle collisions across independent VMs | Shared address space, fatal native crashes, or process-wide OOM |
| **Cluster cookie (TCP)** | Unauthenticated nodes joining the cluster | Network eavesdropping or tampering in transit, or a compromised peer that holds the cookie |
| **Transport encryption (mTLS / QUIC)** | Eavesdropping, active tampering, and untrusted node certificates on the wire | A compromised peer whose certificate and cookie are still valid |
| **`ScriptSandbox` and `VmIsolate`** | Under restricted capability policies (`PureScript`..`VirtualNode`), tenant or plugin BEAM bytecode calling host I/O, looping forever, or exhausting VM memory and atoms | Hostile workloads, hostile native Rust/C dependencies linked into the binary, CPU side channels, or unrestricted `TrustedNode` policies that intentionally grant host capabilities |
| **OS-sandboxed process, container, or microVM** | Hostile native machine code, address-space escape, and (when configured with separate UID, namespaces, seccomp, and `cgroups`/`rlimit` quotas) filesystem, network, CPU, memory, and descriptor abuse | Misconfigured host mounts, overly broad container privileges, or an unprivileged same-UID child process without OS sandboxing and quotas |

## What DREAM assumes about ordinary application code

An ordinary DREAM VM is built for applications running code chosen by their
operator: your BEAM modules, your Rust crates, and your dependencies. Every
layer validates the inputs it owns so malformed data fails with a typed error
instead of corrupting runtime state.

"Trusted" here describes provenance, not perfection: your own code can have
bugs, and process isolation contains them.

## Process isolation contains bugs

A process cannot reach another process's memory, so a crash, a panic, or a
corrupt data structure stays where it happened. A supervisor restarts the
process and the rest of the system continues.

Valid bytecode must not cause undefined behaviour, corrupt another process, or
leave the interpreter in an invalid state. Erlang exceptions and process exits
are normal outcomes; a host panic is a bug.

Queue and memory backstops give defined failure modes rather than multi-tenant
quotas, so a trusted process can still consume enough memory or scheduler time
to affect its neighbours unless placed in a sandboxed isolate.

## VM separation is namespacing

Several VMs can run in one OS process with independent state, lifecycle, and
namespaces. That composes applications and keeps tests hermetic.

They still share one address space and one OS process's authority. A
memory-safety failure in unsafe native code, an exhausted heap, or a fatal
signal takes all of them together.

## Distribution trusts the cluster

A node that knows the cookie is a full participant. DREAM validates framing,
atom-cache references, ETF payloads, and protocol state so malformed traffic
closes the connection rather than being half-interpreted, but an authenticated
peer can execute operations with broad authority.

The cookie is authentication, not authorization. TLS protects the connection in
transit and does not restrict a compromised peer at the other end. Run a DREAM
cluster on a network you control with peers you administer.

## Native Rust runs with full process authority

A native Rust crate is compiled into the executable and runs with the authority
of the OS process. Review native crates the same way you review any Cargo
dependency in your binary.

For Rustler crates, `erlang:load_nif/2` interception activates only compiled-in
Rust code bound to the exact loaded BEAM module generation, and DREAM never
dynamically loads `.so` files in production. Likewise, BEAM compiler `Type`
chunks are treated purely as optimization hints and never elide runtime
memory-safety or bounds checks.

## In-process capability-gated sandboxes (`ScriptSandbox` and `VmIsolate`)

For tenant or plugin BEAM bytecode inside a Rust host, in-process sandboxes
restrict capabilities and bound CPU fuel, memory, and atom growth, whereas
hostile workloads require a separate OS process, container, or microVM
boundary. DREAM offers two complementary in-process APIs:

- **`ScriptSandbox`** ([guide](../guides/script-sandbox.md)) evaluates single
  calls synchronously on the calling thread under one of five monotonic
  `SandboxSurface` capability rings (`PureScript`, `SupervisedActors`,
  `StatefulIsolate`, `VirtualNode`, `TrustedNode`) plus module allowlists,
  reduction fuel budgets, memory and atom caps, and an optional `AuditSink`.
- **`VmIsolate`** (`dreamvm::sandbox::VmIsolate`) runs multi-process isolated
  VMs sharing a read-only `PrevalidatedBootImage`, bounding execution through
  `VirtualIoRealm` (default-deny host I/O with explicit virtual providers and
  audit logging) alongside per-isolate fuel, memory, atom, and process quotas.

```rust,no_run
use dreamvm::sandbox::{SandboxSurface, ScriptEvalError, ScriptSandbox};

fn run_rule(tenant_rule_beam: &[u8]) -> Result<Option<i64>, Box<dyn std::error::Error>> {
    let mut sandbox = ScriptSandbox::builder()
        .with_surface(SandboxSurface::PureScript)
        .with_beam_module(tenant_rule_beam)
        .build()?;
    match sandbox.eval_call::<(i64,), i64>("tenant_rule", "eval", (10,), 20_000) {
        Ok(score) => Ok(Some(score)),
        Err(ScriptEvalError::MemoryQuotaExceeded) => Ok(None),
        Err(err) => Err(err.into()),
    }
}
```

See the [Sandbox and isolate contract](../reference/rust-sdk/sandbox.md) for
the full `ScriptSandbox` and `VmIsolate` configuration types and virtual I/O
providers.

## Hardware and OS boundaries

In-process sandboxes restrict capabilities and bound memory, atom, CPU fuel,
and virtual I/O usage for tenant or plugin BEAM bytecode, and DREAM rejects
dynamic C `.so` loading. They are not an OS security boundary against hostile
workloads, hostile native Rust or C code linked into the same binary, hardware
CPU side channels, or OS-level resource exhaustion outside the VM allocator.

When workloads are hostile, include untrusted native code or third-party C
libraries, or require kernel-enforced isolation, run them in separate OS
processes under explicit OS controls (containers, cgroups, namespaces, seccomp,
or microVMs). See [known limitations](../reference/known-limitations.md) for
current platform boundaries.

## Related

- [Distributed clusters](../guides/distributed-clusters.md) covers cookies,
  EPMD, and cluster setup.
- [Ownership and lifetime](ownership-and-lifetime.md) explains what multiple
  VMs in one process share.
- [Run untrusted BEAM scripts in `ScriptSandbox`](../guides/script-sandbox.md)
  walks through configuring capability, fuel, atom, and memory limits.
- [Sandbox and isolate contract](../reference/rust-sdk/sandbox.md) documents
  `ScriptSandbox` and `VmIsolate` in detail.
