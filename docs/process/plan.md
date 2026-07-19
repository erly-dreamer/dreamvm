# Current work

## Now

DREAM is finishing the v0.8 Rust interoperability work. The current goals are:

- a small, coherent `dreamvm-native` SDK whose APIs compose from an external
  project;
- correct Rust and BEAM process behavior at real runtime boundaries;
- buildable examples for the main ways developers use DREAM;
- concise public and maintainer documentation that describes the current
  project rather than its construction history;
- release checks that fail when required behavior or prerequisites are absent.

Public API contracts come first within that work. Resolve facade shape,
ownership, conversions, errors, cancellation, configuration, and performance
characteristics while pre-1.0 changes are still inexpensive. Packaging beyond
the representative checked workflows follows those contracts and the VM
performance program.

## OTP parity (v0.8)

A second v0.8 thread runs alongside the interoperability work: making almost
every Erlang/Elixir/Gleam project *just work out of the box* on DREAM. The
authoritative tracker is [`otp-parity-gaps.md`](../otp-parity-gaps.md) -- the
deviation register (complements the per-module `beam-compat-matrix.md`); its bar
is that parity is never deferred on a "no consumer yet" basis. That register was
executed end to end (2026-07-18): the high-value "just works" surface is closed
and differential-locked (unix sockets + `socket:sendfile`, `erlang:monitor(port,_)`,
the TLS post-handshake control substrate, `sensitive`/`async_dist` flags,
modern-socket recv reasons, X448, `rand` `exs1024`, the stacktrace call-line fix,
and the full VERIFY sweep -- inets/httpc/eunit/ftp/common_test/asn1-PER/snmp/
megaco/eldap), and roughly six of the register's own gap-claims were corrected to
already-parity under ground truth. Every deviation is documented with a reason;
one intentional deviation (`ssl:update_keys/2` on TLS1.2, where OTP crashes) is
recorded in `otp-parity-gaps.md` and `upstream-issues.md`. The remaining tail --
prioritized in the register's "Remaining work" section and carried in
[backlog.md](backlog.md) -- leads with the eldap boot-eval scheduler wedge (a
real escript bug) and the c-backend full-parity-by-default flip (ADR 0021,
decided but not implemented); SSL staged handshake is in progress. Defaults
policy: the shipped binary is the maximally-capable full-parity build; a lean
build is an explicit `--no-default-features` opt-out (see
[`stewardship/posture.md`](../stewardship/posture.md)).

## Baseline

v0.7.0 is tagged. The normal `just gate` now includes an external consumer
workspace that verifies the one-dependency SDK facade. Canonical process
identities compose across spawn, messaging, codecs, `Node`, and `Fiber`, and
public SDK errors use standard Rust error contracts with inspectable sources.
The SDK surface is application-facing. Reusable Rust services use
`ServiceSpec`, one already-constructed typed value can use `ServiceStart`, and
raw ETF callbacks stay on the named process surface; scheduler-level spawn
plumbing stays in its owning runtime crate. `OwnedTerm` keeps arbitrary detached
BEAM values nameable without exposing the VM's packed term word, including
heterogeneous async and blocking eval calls. Host-side process handles are
scoped to the VM that created them and can await an exact BEAM monitor reason
without becoming owning join handles. Multiple `Vm` instances may run
concurrently with independent lifecycle and VM state.

`dreamvm build` selects explicit minimal, OTP, or Elixir runtime contents and
packs ordered application graphs into one executable. A locked production Mix
project, locked rebar3 project, or Gleam Erlang shipment can enter that same
canonical packer through `[[beam_projects]]`. Generated crates carry the exact
runtime archives selected by the distribution; their digests are exposed in
build info and independently checked by `dreamvm doctor`. Nested Erlang and
Elixir tools route back through the assembled executable. A VM with an empty
host environment gets a private self-tool `PATH` and writable `HOME`, so a
bundled Mix task can start a child Mix VM without borrowing host tools or user
caches. Cargo build scripts can package a Rust-owned OTP application through
`dreamvm-build` and embed it in a minimal runtime. Omitted rebar3 and Gleam
tools use the repository pins and a digest-verified cache. DREAM imports a
matching host executable or downloads a checked official release, then reuses
the cached tool offline. A checked Mix development workflow replaces bundled
source and `priv` content on successive invocations. The checked rebar3
workflow does the same while running the compiler through the assembled OTP
runtime. The checked Gleam workflow uses its external compiler with only the
assembled executable's BEAM tool entries available, then loads two loose
shipments ahead of the bundle. For v0.8, assembly work is limited to defects
that block these representative development and embedding paths. Broader
toolchain acquisition, offline package-cache replay, and production packaging
matrices follow the VM, SDK, and performance work rather than competing with
them.

Embedded distribution can reuse `EpmdLease` and the scheduler-facing
`DreamNode::drive_scheduler_once` cycle. `DistributionRuntime` owns the inbound
handshake task and orders listener close, scheduler drain, peer teardown, and
EPMD shutdown through the VM-local `SchedulerRuntimeService` lifecycle.
That lifecycle can create a service on every scheduler worker and finishes
workers before releasing coordinator resources. Named distribution uses those
worker cycles for ordered outbound work and routes inbound process work through
migration-stable producers; real two-worker tests cover connection,
relationships, lifecycle fanout, owner migration, and shutdown.
`NamedNodeConfig` and `VmConfigNodeExt` provide the SDK-facing composition
for owned and borrowed `Vm` runtimes. Node identity, cookie, creation,
listener, and `net_kernel` are established before requested applications start;
later application failure aborts the service and releases its network resources.
The primitive deliberately adds no seed list or periodic reconnect sweep.
`LocalClusterConfig` supplies the narrow in-process composition: declared
members form a startup-verified full mesh, share one EPMD lease and Tokio
runtime, retain independent VM state, and roll back partial boot in reverse
order. Dynamic membership and production reconnect cadence remain separate
topology policy.

`just gate` now applies strict rustdoc warnings to every workspace library and
proc macro. Shared OTP test discovery lives in `dreamvm-test-toolchain`; the
workspace's OTP-, Elixir-, and PTY-backed tests use it instead of naming one
developer's installation paths.

The Gate-2 JIT coverage program is active: A0's versioned per-MFA dispatch
slots landed with a measured PROCEED verdict
([the A0 run record](../perf/runs/a0-dispatch-slot-2026-07-17.md)), and A1
(general cross-module calls) is on main. Versioned dispatch slots are the sole
external-call scheme; the baked external-dispatch machinery is deleted.
Cross-module calls inside recursion SCC members or their non-member call-outs
remain interpreted until deoptimization can preserve the call-out's staged
input arguments. The internal AOT foundation now fixes the versioned native
entry/context ABI, exact persistent artifact identity, and deliberately narrow
static-link target contract; it does not yet emit, link, register, or execute
an artifact and is not a public capability. Shared Cranelift declaration,
definition, and lowering are now backend-neutral; JIT builder setup,
finalization, pointer extraction, poison handling, dispatch, and invocation
remain in the JIT adapter. ABI-headed private frame, code, and runtime layouts
now use the durable two-pointer native entry directly. Code-load epochs and
dispatch slots resolve through the immutable code binding, with deterministic
slot ordinals and compiled-code ownership; call-scoped BIF, module, unwind, and
process services live in the frame. Typed per-body materialization stores now
cover literal boxes (including nested flagged operands), select tables, operand
vectors, and bit-syntax command vectors; generated code reaches them only by
stable `CodeCtx` ordinals. Direct local calls pair their backend-local text
relocation with the callee's exact context, including SCC two-phase bindings,
tail wrappers, and shared fused/resume bodies. This size-negotiated extension
bumps the native ABI from 1.0 to 1.1. The stable runtime-helper catalog then
advances it to 1.2: 69 explicit semantic ordinals bind through a validated
process-lifetime `RuntimeCtx` table, and generated code calls the selected
address indirectly without private helper symbols or addresses in reusable
text. Runtime JIT state now uses
exact raw source identity or a process-local synthetic discriminator, and only
the live generation may publish through the current-code MFA dispatch slot;
committed old/current real-BEAM coverage pins concurrent post-reload warming.
Deterministic artifact-local definition names now use the exact artifact
digest, entry label, and typed role, while JIT reload keeps a separate process
namespace. A canonical value-only per-module artifact plan now closes S3d
local-native call-outs and recursion-SCC non-member call-outs as definitions in
the same graph. Entry-label edges resolve to their actual catalog identity,
including fused and tail roles; internal body retention remains separately
classified. Artifact admission uses a fixed versioned policy and cannot vary
with JIT benchmark environment controls. The next AOT increment is an object
adapter and inspection coverage consuming this graph; no object product or
runtime registration exists yet.

The accepted pre-lowered BootImage boundary fixes IR-codec, envelope,
exact-source admission, and same-source raw-fallback ownership. Its two
internal format slices are implemented: `dreamvm-ir` owns the exhaustive
relocatable module codec and lowering-recorded atom plan, while
`dreamvm-boot-image` owns the deterministic bounded multi-source envelope,
exact metadata, integrity checks, and typed applicability results over opaque
payloads. The code-server admission stage is now implemented: ordinary
resolution records an eligible origin only for the exact embedded OTP/Elixir
winner, then shared module preparation performs non-mutating validation, same-
source raw fallback, and terminal live binding across ordinary loader paths.
No build or CLI producer/carrying workflow exists yet. The remaining stages
are CLI generation and carrying, then fixed-boot-set differential coverage and
measurement. It remains independent of AOT while sharing exact raw-source
provenance.

The Rust LiveView foundation is landed — the `dreamvm-liveview`
crate pair, the DREAM-shipped Elixir adapter, and an end-to-end `/counter`
acceptance demo over real Phoenix channels — with the reusable mapping
decisions in [`rust-liveview.md`](../design/rust-liveview.md). The
testing-experience program is landing against
[`testing-experience.md`](../design/testing-experience.md): Pillar 1 (hermetic
in-process clusters — `TestCluster` over `LocalCluster` with stable-identity
kill/restart failover) and Pillar 2 (distribution fault injection —
connection-level partition/heal/sever plus frame-level drop/reorder/duplicate)
are on main, test-capability-gated with zero production-transport cost, and
Pillar 3's per-VM virtual-clock seam has landed with its freeze/advance verb
surface as the next slice. The pluggable-transport shape the in-memory
transport needs is proposed in
[ADR 0035](../decisions/0035-pluggable-distribution-transport.md) (a cross-repo
erly decision, not yet accepted). The 2026-07 public API contract review is in
[`17-contract-review-2026-07.md`](../rust-interop/17-contract-review-2026-07.md).
On correctness: modern-socket IPv6 controls, `recvmsg`, and `sendmsg` ancillary
now match OTP under differential test, and a JIT recursion-call-out
use-after-free that broke `dialyzer --build_plt` is fixed. On performance, a
receive-path O(n²) in the inbox exit predicates was fixed (timer workload ~21x);
`socket_recv_list` GC-evacuation and the ring/gen_server ratio rises remain open
in the [2026-07-17 rebaseline](../perf/runs/subsystem-rebaseline-2026-07-17.md).
The cold-start rig can now build and identify an all-Deflated archive or a
script-derived hybrid which stores only no-dot boot BEAM entries; the shipped
default remains all-Deflated until a representative quiet-host A/B supports a
change.
`just preflight` is certified green on the current development host (under a
UTF-8 locale — see the acceptance/test-infra backlog); the strict acceptance
suite remains the outstanding release evidence.

Use `just gate` before routine commits and `just preflight` at integration and
release checkpoints. The durable milestone queue remains in
[backlog.md](backlog.md).
