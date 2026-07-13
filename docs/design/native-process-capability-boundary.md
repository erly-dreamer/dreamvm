# Native-process compile boundary

How a Rust application can use DREAM's process model without linking the BEAM
execution engine. This is a compile-time capability boundary. Runtime bundles
remain the separate choice of which BEAM files a BEAM-capable executable
carries or loads.

Status: the public feature boundary and dependency-graph checks are
implemented. The BEAM scheduler still needs to delegate its common lifecycle
work to `ProcessKernel`; see "Implementation status" below.

## Cost before the boundary

`examples/process-homes` depends only on `dreamvm-native` and starts
`DreamConfig::new()` without an OTP payload. A release build on 2026-07-13
still had this shape:

| Measurement | Current build |
|---|---:|
| Executable | 29,811,808 bytes |
| Text section | 22,451,942 bytes |
| Unique normal dependency packages | 472 |

The normal dependency graph includes `dreamvm`, `dreamvm-interp`, `dreamvm-ir`,
`dreamvm-loader`, `dreamvm-code-server`, `dreamvm-ets`,
`dreamvm-distribution`, `dreamvm-bif-ssl`, `dreamvm-bif-crypto`, and
`dreamvm-bif-zstd`. This is compile-time cost even though the selected runtime
bundle contains no OTP code.

The direct edge is:

```text
process-homes
  -> dreamvm-native
    -> dreamvm-host-runtime
      -> dreamvm
```

It is not the only edge. `dreamvm-native` and `dreamvm-host-runtime` also name
`dreamvm-sched`, and `dreamvm-sched` unconditionally names the interpreter, IR,
loader, code server, ETS, ports, inet, SSL, logging, and persistent terms.
`dreamvm-host-runtime` independently names distribution.

A local probe replaced the transient `dreamvm::Vm` used by `Dream::start` with
`Scheduler::with_environment` and an empty `BifTable`. That removed `dreamvm`,
zstd, and jiffy from the normal graph, but the executable was still 27,518,752
bytes with a 20,563,194-byte text section and 460 unique normal dependency
packages. SSL, crypto, password hashing, the interpreter, IR, ETS, and
distribution all remained. The probe was reverted; it measured the seam, not a
shippable configuration.

After the feature boundary, the same example and host toolchain produced:

| Measurement | Native-only build |
|---|---:|
| Executable | 3,513,560 bytes |
| Text section | 2,530,253 bytes |
| Unique normal dependency packages | 129 |

These measurements explain why the boundary exists; they are not release
gates. Rust toolchain and linker changes can move the byte counts. The forbidden
dependency assertions below are the stable contract.

## Decision

Do not put a `native-processes` label on the current scheduler graph. Hiding
BEAM-facing methods while retaining the complete execution engine would make
the API promise false.

Build one coarse, additive boundary:

- `native-processes` provides process identities, mailboxes, links, monitors,
  supervision, the async/thread/fiber homes, local routing, shutdown, and the
  Rust-facing `Dream` and `Node` APIs needed to use them.
- `beam` adds bytecode loading and execution, BIF dispatch, ETS, ports, BEAM
  distribution, code paths, and runtime bundles.
- `dreamvm-native` enables both by default. Existing applications keep the
  complete VM unless they deliberately disable default features.
- `beam` implies `native-processes`. Cargo feature unification can therefore
  only add capability; it cannot silently remove behavior required by another
  dependency.
- Erlang, Elixir, Gleam, OTP profiles, and individual BIF families do not
  become Cargo features. They are payload or assembly choices within a
  BEAM-capable build.

The public spelling should be explicit:

```toml
[dependencies]
dreamvm-native = { path = "../dreamvm/crates/dreamvm-native", default-features = false, features = ["native-processes"] }
```

An application that uses the default dependency declaration receives `beam`.
This keeps the common path unsurprising and makes the smaller artifact a
deliberate constraint.

## Required seam

The scheduler currently combines two things that must remain behaviorally
coherent but need not compile together:

1. A process kernel: `ProcessTable`, identity and local routing, native hosts,
   signal delivery, links and monitors, timers needed by native homes,
   scheduler wakeups, and shutdown.
2. A BEAM engine: `Task<LatencyPolicy>`, `ProcessImpl`, `DreamModule`, BIF
   dispatch tables, code loading, ETS, ports, socket registries, boot
   controllers, and bytecode-specific run-loop branches.

Native hosts already do not use `Task`: `SchedulerIo::rust_hosts` stores
`DriveRustProcess` values and `drive_rust_hosts` advances them from their
`ProcessTable` mailboxes. That is the extraction seam. The work is to make the
process kernel own that path instead of making it a side pass inside a
BEAM-shaped scheduler.

Keep one process table and one set of lifecycle rules. A second native-only
scheduler implementation would duplicate the difficult semantics and drift.
The BEAM engine should be an optional component attached to the same kernel.

## Implementation status

The public boundary now has the intended shape:

- `dreamvm-native` defaults to `beam`, and `beam` implies `native-processes`;
- `examples/native-supervision` and `examples/process-homes` request only
  `native-processes`;
- native embedding starts `ProcessKernel` directly, with no placeholder BEAM
  registries;
- eval, code paths, runtime bundles, ETS, distribution composition, BIF
  authoring, and native registration from BEAM are absent from the native-only
  Rust surface; and
- `cargo xtask check-sdk-consumer` rejects every forbidden package family from
  the native-only normal dependency graph and builds a mixed consumer to prove
  Cargo feature unification adds the full BEAM capability.

One architectural step remains. The native-only driver owns its process table,
host ingress, native hosts, fibers, timers, and shutdown, while the existing
BEAM `Scheduler` still owns parallel copies of that common machinery. The two
paths use the same lower-level process types and protocols, but the BEAM
scheduler does not yet contain and delegate to `ProcessKernel`. This is a real
drift risk, not cosmetic cleanup. Finish the extraction before calling the
process-kernel design complete.

## Implementation sequence

Each step should preserve the default build and pass `just gate` before the
next step begins.

- Extract a `ProcessKernel` inside `dreamvm-sched` without feature gates. Move
  native-host storage and driving, the process table, local ingress, lifecycle
  signal handling, native timers, wake notification, and common shutdown into
  it. `Scheduler` delegates to the kernel. This is a behavior-neutral refactor.
- Separate scheduler I/O into common local ingress and BEAM I/O. Distribution,
  ports, socket delivery, native callback into BEAM, and BEAM eval ingress
  belong to the latter. Do not use empty placeholder registries in the native
  build.
- Put `Task<LatencyPolicy>`, the BEAM pool, `Environment`, controllers, module
  loading, interpreter dispatch, and BEAM-only run-loop drains behind one
  internal `beam` feature on `dreamvm-sched`. The native drive loop must build
  without `dreamvm-interp`, `dreamvm-ir`, `dreamvm-loader`, `dreamvm-ets`, or
  any `dreamvm-bif-*` crate.
- Split `dreamvm-host-runtime` along the same boundary. The always-built side
  owns native process homes and local `Dream`/`Node` lifecycle. Its `beam`
  feature adds eval, code paths, runtime bundles, ETS facades, distribution
  composition, and native-import validation that inspects BEAM exports.
- Forward the two public features through `dreamvm-native`. Keep internal
  component features undocumented implementation details; users choose only
  `native-processes` or the additive `beam` capability.
- Keep `examples/native-supervision` and `examples/process-homes` on the
  explicit native-only declaration and retain their behavior tests. Keep a
  small BEAM consumer on the default features so both public configurations
  compile and run in CI.

The first extraction should not attempt to reduce every native-process
dependency. `dreamvm-term`, messaging, codecs, fibers, process lifecycle, and
the erly behavior cores are the product in this configuration. The acceptance
test is removal of the BEAM engine families, not an arbitrary byte target.

## Compile and link checks

CI needs both positive and negative evidence:

- `cargo check` and tests for `dreamvm-native` with default features;
- `cargo check` and the native-supervision and process-homes tests with
  `--no-default-features --features native-processes`;
- a feature-unification fixture with one dependency requesting
  `native-processes` and another requesting `beam`, proving the result is the
  additive full build;
- dependency-graph assertions that both native-only example graphs have no
  `dreamvm`, interpreter, IR, loader, code server, ETS, distribution, ports,
  or BIF implementation crates;
- release artifact measurements (`stat` and `size`) recorded by the example's
  size check. Use the dependency assertions as the stable gate; toolchain and
  linker changes make an exact byte ceiling brittle.

Feature-gated API compile tests should also prove that code paths and runtime
bundles are absent from the native-only surface, rather than present and
failing at runtime. The capability choice is known at compile time, so the type
surface should tell the truth.

## Not part of this boundary

- A minimal runtime bundle does not imply a native-only executable. It remains
  useful for a BEAM-capable program that supplies its own modules or filesystem
  code path.
- A native-only in-process VM is not a hostile-code sandbox. It narrows linked
  capability and attack surface, but process isolation and OS policy remain a
  separate design.
- Per-subsystem Cargo switches are not a follow-up to this work. If a future
  product needs a third coarse capability, it requires its own measured use
  case and coherent API contract.
