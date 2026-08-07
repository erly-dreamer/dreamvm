# Troubleshooting

This page covers the problems that show up while building DREAM, assembling an
application, and running one for the first time. For a node that is already
running and misbehaving in production, use the
[diagnostic runbook](../reference/operations/diagnostics.md), which is organised by symptom.

## Building DREAM

### The build cannot find erly

DREAM's workspace refers to the [erly](https://github.com/dreamvm/erly) crates
by relative path, and expects that checkout as a sibling directory:

```text
parent/
├── dreamvm/
└── erly/
```

Clone erly next to DREAM rather than inside it. A checkout somewhere else does
not work without editing the workspace manifest.

### A toolchain is missing or the wrong version

DREAM pins Rust, Erlang, Elixir, and Gleam. Install them all with:

```console
mise install
mise current
```

`mise current` shows what is actually active, which is the thing to check when
a build fails in a way that suggests the wrong compiler.

Two pins have to agree: `rust-toolchain.toml` is the value of record for the
Rust compiler, and `mise.toml` carries a matching entry. If `mise` sets
`RUSTUP_TOOLCHAIN`, it overrides `rust-toolchain.toml` silently — so when the
compiler is not the one you expect, check both.

### The default build wants Erlang and Elixir

That is expected. The default CLI build compiles the Erlang and Elixir standard
libraries *into* the binary, so those toolchains are needed at build time. The
resulting executable needs neither at run time.

A Rust-only application avoids this entirely by disabling default features and
enabling `native-processes`.

### `just preflight` fails before running any tests

Preflight checks its prerequisites first and fails rather than skipping
coverage. Run `mise install` and try again; on a fresh checkout that is usually
all that is needed. `cargo xtask check-preflight-prerequisites` reports exactly
which prerequisite is missing.

## Compiling against the SDK

### A `#[bif]` fails to compile with a missing `__BIF_MODULE`

The function has no BEAM module. Either name one for the whole crate with
`bif_module!("my_module");`, or set it on the individual function with a
`module = "my_module"` key in its `#[bif(...)]` attribute.

### A BIF taking `&mut dyn EnvOps` does not compile

Add `wants_env = true` to the attribute. The environment parameter is opt-in,
and it does not count toward the BEAM arity:

```rust
#[bif(module = "my_module", name = "add", arity = 2, wants_env = true)]
fn add(env: &mut dyn EnvOps, a: u64, b: u64) -> u64 { /* ... */ }
```

A dirty BIF cannot take `wants_env` or `wants_process` — it does not run where
those contexts are valid.

### A type will not encode or decode

Every type crossing the boundary needs `Encode`, `Decode`, or both, and so does
every field inside it. If a field is a `Vec<u8>` that should be a binary, use
`Bytes` — `Vec<u8>` encodes as a list of integers, which is valid but rarely
what you meant.

### `ExitReason::stop` is not found

`stop` and `shutdown` come from the `ExitReasonExt` trait. It is in the
prelude, so `use dreamvm_native::prelude::*;` is usually the fix.

## Assembling an application

### The manifest is rejected with an unknown field

`dream.build.toml` sections reject unknown keys, so a typo or a key in the
wrong section fails the parse rather than being ignored. Two that catch people
out:

- `rustler_shim` belongs on a crate entry under `[native]`, not in a section of
  its own.
- There is no `[build]` section.

```toml
[native]
crates = [
  { name = "my_nif", path = "native/my_nif", rustler_shim = true },
]
```

### A native crate is not found

Each crate entry needs exactly one source: a registry `version`, a `git` URL,
or a local `path`. A relative `path` resolves from the manifest's directory.

### The build resolves different dependency versions than expected

Pass `--locked` to require the existing `dream.build.lock` instead of
re-resolving. Use it in CI for the same reason you use `cargo build --locked`.

## Starting a VM

### `Vm::start` fails or the VM has no BEAM code

`VmConfig::new()` starts with an *empty* code path. A BEAM-capable build still
has to be told where the libraries are and what to start:

```rust
let config = VmConfig::new()
    .library_dirs([otp_root.join("lib")])
    .start_application("kernel");
```

If the application should not need BEAM code at all, use the native-only
feature set and skip this.

### `TestVmError::NoOtpRoot` in a test

OTP discovery failed. The typed error exists so a test can tell a missing
toolchain apart from a failure in the code under test — treat it as an
environment problem, not a test failure.

### `SpawnError::ThreadPoolSaturated`

You reached the thread-process ceiling. Either raise it with
`VmConfig::new().thread_ceiling(n)`, or use an async process instead: thread
processes are meant to be scarce, and needing many usually means the work does
not really block. See [Process homes](process-homes.md).

### `SpawnError::VmStopped` or `AtomInternError::VmStopped`

The VM is shutting down or already stopped. Operations are refused rather than
queued once ingress closes. Check the ownership: the `Vm` value owns the VM's
lifetime, and dropping it tears the VM down even if `Node` handles still exist.

## Calling across the boundary

### A call returns `Timeout`

The callee did not reply within the deadline. Distinguish three causes before
raising the timeout: the process may be dead (a monitor tells you), its mailbox
may be backed up (`process_info(Pid, [message_queue_len])`), or a handler may
be blocking the scheduler it shares with others.

Raising the timeout only helps the second case, and only if the backlog is
temporary.

### `ImportError::Undef`

The target module or function does not exist in the running VM. Check that the
module is loaded and the function exported, that an Elixir module carries its
`Elixir.` prefix, and that the arity matches — a typed import's arity comes
from its parameter count.

### `ImportError::Unavailable`

This VM has no BEAM engine, so there is nothing to call. The build selected
`native-processes` without the default `beam` feature.

### Messages arrive as `Delivery::Foreign`

The term matched neither an OTP envelope nor your protocol, so DREAM handed it
back whole rather than dropping it. Usually the sender's shape and the
receiver's type disagree — check whether the type is `#[term(tuple)]` on one
side and a map on the other.

This is a normal thing to receive, not necessarily a bug: any process may send
any term to any mailbox.

### A destination is reported as unroutable

A native-only runtime has no BEAM resolver, so `global` and `via` destinations
cannot be resolved. Plain pids, registered names, and `{Name, Node}` still
work.

## Running a node

### The node will not start, or cannot join a cluster

The [diagnostic runbook](../reference/operations/diagnostics.md) covers these by symptom.
Start with `dreamvm doctor` to check the installation, and `dreamvm daemon
--config dream.toml --check` to validate configuration without starting
anything.

### Rust panics do not crash the VM

Working as intended. A panic in a native process is caught and converted into a
`{rust_panic, Message}` exit signal; that process dies and the VM keeps
running. Look for the exit in your logs or supervisor reports rather than
expecting a process abort. See
[Errors and process lifecycle](errors-and-lifecycle.md).

### Behaviour differs from Erlang/OTP

That is a bug unless it is documented as an additive extension. Keep the
smallest reproducer, run it on both DREAM and the pinned OTP release, and check
[OTP parity gaps](../reference/otp-parity-gaps.md) and the
[compatibility matrix](../reference/beam-compat-matrix.md) to see whether it is already
known.

## What to read next

- [Diagnostic runbook](../reference/operations/diagnostics.md) — symptom-first triage for a
  running node.
- [Known limitations](../reference/known-limitations.md) — what is not supported yet.
- [Glossary](../reference/glossary.md) — unfamiliar terms.
