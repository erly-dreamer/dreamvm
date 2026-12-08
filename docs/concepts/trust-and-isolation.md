# Trust and isolation boundaries

If an Elixir worker raises an exception, its supervisor can start a fresh
worker. If a native library crashes the operating system (OS) process, the
supervisor goes down with it. When you embed DREAM in Rust, the boundary you
choose determines which of those failures your application can survive.

## Summary of boundaries

- **BEAM process.** A worker has private state and a mailbox. A supervisor
  can observe its exit and decide whether to restart it.
- **VM.** Two VMs in a Rust host can each register a worker under the same
  name and stop independently. Both depend on the host staying alive.
- **Cluster connection.** A shared cookie authenticates peers. An encrypted
  transport such as mutual TLS or QUIC also protects traffic in transit.
- **In-process sandbox.** A Rust host can restrict which operations guest
  bytecode can call and how much VM-managed memory and execution fuel it gets.
- **OS boundary.** A separate process with suitable OS permissions and
  quotas can isolate hostile code and enforce limits outside the VM.

## What DREAM assumes about ordinary application code

An ordinary VM runs the BEAM modules and native dependencies its operator
chooses. DREAM validates bytecode and checks data at protocol boundaries,
so malformed input can produce an error. The operator still decides which
code may use the host's files, network connections, and other resources.

## Process isolation contains bugs

A BEAM process changes its own private state and communicates by sending
messages. If it exits halfway through a calculation, another process can
observe the exit through a monitor. Links can propagate the exit, and a
supervisor can apply its restart policy. Messages already sent and changes
already made to shared tables survive according to their own lifetimes.

An ordinary process shares the VM's memory and scheduler capacity with its
neighbours. Process isolation by itself gives each worker no fixed memory
allowance.

## VM separation is namespacing

If two tests need the same registered name, each can start its own VM in the
test process. Each VM has its own registry and lifecycle, so stopping one
leaves the other's workers running. A fatal signal, native memory fault, or
process-wide memory exhaustion can still take down both.

## Distribution trusts the cluster

A node with the shared cookie can join a TCP distribution cluster and act as
a trusted peer. DREAM checks distribution frames and closes malformed
connections. A valid cookie alone gives an unencrypted connection no
protection against eavesdropping or tampering.

Use authenticated transport encryption when traffic must stay private.
Even with encryption, a peer that holds valid credentials has broad authority
in the cluster. Admit nodes you administer.

## Native Rust runs with full process authority

A native Rust dependency linked into your application can use the OS
permissions of the executable. That includes Rust called from BEAM code.
For Rustler libraries, Erlang's `erlang:load_nif/2` activates compiled-in
native functions for the matching loaded module generation. Production DREAM
doesn't dynamically load arbitrary native shared libraries.

Compiler type information in a `.beam` file can guide optimization.
Memory-safety and bounds checks still apply.

## In-process capability-gated sandboxes (`ScriptSandbox` and `VmIsolate`)

For a rule written in Erlang or Elixir, the Rust host can load the compiled
module into a `ScriptSandbox`. The chosen surface controls which built-in
functions it can use, and a fuel budget limits how much execution a call can
consume.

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

Here the host calls the rule on its own thread with 20,000 reductions of fuel.
It can distinguish a memory quota failure from a score returned by the rule.
The sandbox also supports module allowlists, atom limits, and auditing.

When guest processes need to exchange messages, `VmIsolate` gives them their
own VM state and process quotas. Isolates can share a read-only boot image.
The host can supply virtual I/O providers for selected operations. The
[sandbox and isolate contract](../reference/rust-sdk/sandbox.md) lists the
capabilities of each surface, from `PureScript` to unrestricted `TrustedNode`.

## Hardware and OS boundaries

For hostile bytecode or untrusted native code, run the workload in a separate
OS process with explicit controls. A sandboxed process, container, or microVM
can have its own filesystem view, network policy, and CPU and memory quotas.
A child running under your own user account still has the permissions you
leave it.

VM fuel and memory accounting cover work and allocations the VM controls.
They can't contain unsafe native code in the same address space, impose
host-wide resource limits, or prevent hardware side channels. Check the
[known limitations](../reference/known-limitations.md) for platform boundaries.

## Related

- [Distributed clusters](../guides/distributed-clusters.md) covers cookies and cluster setup.
- [Ownership and lifetime](ownership-and-lifetime.md) explains how a Rust host stops one VM.
- [Run untrusted BEAM scripts in `ScriptSandbox`](../guides/script-sandbox.md) walks through setting capability and resource limits.
