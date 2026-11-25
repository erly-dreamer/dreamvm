# Trust model

DREAM is designed for applications that run code chosen by their operator. The
current in-process VM is not a boundary between hostile tenants. Each layer
still validates the inputs it owns so malformed data fails predictably instead
of corrupting runtime state.

## Format and loader boundaries

The loader and the erly format crates accept bytes produced by the operator's
toolchain. They must:

- reject malformed or unsupported input with typed, useful errors;
- enforce format limits before allocating or indexing from encoded lengths; and
- leave no partially loaded module behind after a failure.

These crates do not authenticate `.beam` files or promise that their limits
make arbitrary attacker-controlled bytecode safe to execute. A deployment that
needs provenance checks should perform them before loading the file.

## Runtime boundary

Runtime crates accept bytecode only after loader validation. Valid bytecode
must not cause undefined behaviour, corrupt another process, or put the
interpreter into an invalid state. Erlang exceptions and process exits are
normal runtime outcomes; a host panic or memory-safety failure is not.

Reduction accounting, scheduling, mailbox ordering, links, and monitors remain
correct even when a workload is inconvenient or unusually large. Backstops on
queues and memory provide defined failure modes, but they are not resource
quotas suitable for hostile multi-tenancy.

### Compiler type information

The JIT may use a supported `Type` chunk to remove checks whose failure could
only change the computed value. Unknown chunk versions are ignored. Compiler
facts never remove a check that protects memory safety, such as a tuple or
binary bounds check, unless the loader independently validates the exact fact.

This distinction lets trusted compiler output improve code generation without
turning a bad hint into an out-of-bounds access.

## Distribution boundary

Distribution peers that know the cookie are trusted participants. DREAM still
validates framing, atom-cache references, ETF payloads, and protocol state.
Malformed traffic produces a protocol error and closes the connection rather
than being interpreted partially.

An authenticated Erlang distribution peer can execute operations with broad
authority. A cookie is authentication, not a capability system. TLS protects
the connection in transit; it does not make a compromised peer safe.

Alternative transports or cluster protocols may add narrower capabilities in
the future. They need an explicit protocol and threat model and must not be
presented as stronger isolation for the existing OTP distribution path.

## Native Rust boundary

Rust processes and BIFs run inside the VM's process model, but their code is
part of the host application. DREAM contains ordinary panics at the native
dispatch boundary when unwinding is available; it cannot contain arbitrary
unsafe code, blocking syscalls, process-wide state mutation, or an abort.

Native resources are shared only through their declared APIs. Poisoning and
close semantics prevent a caught panic from exposing partially mutated state.
The crate that owns a native resource is responsible for documenting any
additional thread-safety or reentrancy requirements.

The `rustler` drop-in shim's module-keyed `load_nif` interception is a native
Rust boundary, not a code-loading one. When an unmodified Rustler wrapper calls
`erlang:load_nif(Basename, _)`, DREAM has no `.so` to load; the wrapper's
functions are `#[bif]`s compiled into this executable. `init!` registers a
`ModuleNifInterception` keyed on the module, and DREAM answers a direct load
with `ok` only when the same native crate owns linked `#[bif]`s, automatic
resource declarations, or a load callback for that module.
The exact calling code object must also be a pending or current generation in
that VM's code server. A same-module BIF from another crate, an unregistered
code object, old code, or dynamic apply cannot activate the registration.
Faking the load is sound because those functions are the developer's own
compiled-in code, confirmed present before the fake fires; it is not an
untrusted `.so`. No shared object is opened, no bytes from outside the build are
trusted, loaded state is isolated per VM and code generation, and a registration
with no owned surface still gets the honest `{error, {load, not_supported}}`.
Resource-only and callback-only declarations are owned surfaces. Their
registration transaction is local to the exact load attempt, the callback runs
outside the code-server lock, and only an exact non-stale attempt token can
publish the immutable generation set. Callback side effects remain ordinary
host-process effects and cannot be rolled back. Registration metadata does not
make resource values a sandbox or hostile-tenant boundary. This path is
additive to the curated basename-keyed interceptions, whose verified versions
are unchanged.

Linked presence also does not authorize dispatch before that transaction
commits. The interpreter gates local wrapper interception, ordinary MFA calls,
and synchronous external-fun re-entry by exact native owner, VM, and current or
retained-old generation before decoding or entering the Rust body. A vetoed
load, unactivated replacement, foreign module object, or same-named module in
another VM cannot borrow an outer thread-local resource generation. Rejection
has the wrapper's ordinary `nif_not_loaded` shape.

## Sandboxing and multiple VMs

VM ownership is useful for lifecycle, namespaces, testing, and application
composition. It does not by itself create an OS security boundary: VMs in one
process share the address space and the authority of that process.

DREAM ships additive in-process BEAM isolation via `ScriptSandbox` and
`SandboxedIsolate` (`dreamvm::sandbox`). These APIs run compiled BEAM modules
with explicit capability surfaces (`BifVisibilityMask`), hard memory caps
(`IsolateMemoryQuota`), bounded per-isolate atom creation
(`IsolateAtomDeltaPolicy`), deterministic CPU reduction limits
(`IsolateFuelBudget`), and default-deny virtual I/O (`VirtualIoRealm`). They
contain runaway loops, excessive memory or atom growth, and unintended host
access inside BEAM bytecode, while letting multiple isolates safely share a
read-only `PrevalidatedBootImage`.

In-process isolates are still **not** an OS kernel boundary against hostile
native code, speculative execution side channels, or arbitrary OS-level
exploitation. Hostile native workloads and untrusted multi-tenant code that
require kernel-enforced isolation still need a separate OS process plus
explicit OS controls (such as containers, seccomp, or cgroups). Every sandbox
claim must name what is isolated, which resources are capped, and which host
boundaries remain shared.

## Review rule

When adding a boundary, state:

- who chooses the input;
- which validation happens before it is trusted;
- the largest resource commitment it can trigger;
- how failure is reported; and
- whether the boundary is for correctness, fault containment, or security.

Do not use "single tenant" as a substitute for that reasoning. It explains the
current threat model, not an exemption from well-defined failure behaviour.
