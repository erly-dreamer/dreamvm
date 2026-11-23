# Native dev hot-reload and polyglot development loop

Status: Current.

Governed by [ADR 0066](../../decisions/0066-dev-only-pinned-dlopen-reload-boundary.md)
and owned at Layer 8 by [`dreamvm-dev-reload`](../../crates/dreamvm-dev-reload.md)
and [`dreamvm-cli`](../../crates/dreamvm-cli.md) (`src/dev_cmd.rs`).

## Architectural goals

1. Keep `dreamvm-cli`, `dreamvm-host-runtime`, `dreamvm-native`, and all seven
   `dreamvm-core-*` crates `100%` `#![forbid(unsafe_code)]`.
2. Compile `dlopen` machinery out of `--release` production binaries so shipped
   executables retain static dispatch and zero dynamic-loader surface.
3. Reload leaf Rust crates (`#[rustler::nif]`, `#[bif]`, `#[resource]`,
   `#[derive(Service)]`, `dreamvm-liveview`) in process without invalidating
   in-flight scheduler frames, `Drop` vtables, or unchanged-layout resource
   handles.
4. Preserve listening TCP sockets across outer-Rust binary rebuilds via safe
   POSIX `SCM_RIGHTS` descriptor transfer.

## Layer boundaries

```mermaid
flowchart TD
    CLI["dreamvm-cli (Layer 8: dev_cmd.rs)"] --> DEV["dreamvm-dev-reload (Layer 8)"]
    CLI --> HOST["dreamvm-host-runtime (Layer 6: code_info, dev_handoff)"]
    NAT["dreamvm-native (Layer 7: pub mod dev)"] --> HOST
    DEV --> CODE["dreamvm-core-code (Layer 6: CodeServer dev hooks)"]
    DEV --> BIF["dreamvm-core-bif (Layer 4: DEV_BIF_TABLE)"]
    DEV --> RES["dreamvm-resources (Layer 4: layout & crate snapshots)"]
    RES --> HEAP["dreamvm-core-heap (Layer 3: ColdResourceTable layout_hash)"]
```

- `dreamvm-core-heap` (`cold_resources.rs`) owns `LayoutHasher`,
  `ResourceLayoutMeta { type_name, layout_hash, dylib_gen }`, and
  `get_resource_arc_checked_layout`, refusing downcasts before `Any::downcast`
  whenever `entry.layout_hash != expected_layout_hash`.
- `dreamvm-resources` stores sans-I/O layout metadata, `ResourceReloadAction`,
  `ServiceReloadAction`, and `LoadedDevCrateInfo` so Layer 6 (`code_info.rs`)
  reads Layer 8 reload metrics without an upward dependency.
- `dreamvm-core-bif` (`registry.rs`) guards `DEV_BIF_TABLE` behind a relaxed/acquire
  `HAS_DEV_BIF_OVERRIDES` `AtomicBool` (`false` throughout production and test
  runs that load no dev `cdylib`). Overriding an existing linked `(M, F, A)`
  updates its static slot override in place so populated `BifIC` caches execute
  the new function pointer on the next call; newly added functions receive
  stable dynamic indices starting at `DEV_DYNAMIC_BIF_BASE`.
- `dreamvm-rustler-shim` (`core_rustler/runtime.rs`) lifts the
  `predecessor_has_nif` upgrade rejection strictly when
  `(self.callbacks.dev_reload_enabled)()` is `true`, and routes leaf `cdylib`
  NIF calls back into the host's `ATTACHED_VM_HOSTS` table via
  `install_host_nif_dispatch_proxy`.
- `dreamvm-dev-reload` (`src/dlopen_ffi.rs`, `< 150` lines) confines the single
  audited `#[allow(unsafe_code)]` module behind
  `#[cfg(all(unix, feature = "dev-reload", any(debug_assertions, feature = "force-dev-reload")))]`.

## `DreamDevHostVtable` and synthetic `cdylib` shims

User crates frequently set `#![forbid(unsafe_code)]`, which forbids emitting
`#[unsafe(no_mangle)]` or `unsafe impl GlobalAlloc` inside user crate source.
`dreamvm_dev_reload::build_dev_leaf_cdylib` instead generates a tiny synthetic
wrapper crate (`dreamvm-dev-shim-<pkg>`) under `$CARGO_TARGET_DIR/dream-dev-rustler/`
that links the unmodified user crate as a normal safe dependency, patches
`rustler` and `dreamvm-native` to the active DREAM workspace crates, installs
`DevHostProxyAlloc` as `#[global_allocator]`, embeds `__DREAMVM_ABI_STAMP`
(`AbiStamp::HOST`, `64` bytes), and exports `__dreamvm_dev_register`.

`DevReloadRegistry::load_crate_generation` copies each built library to a
unique path (`lib<crate>_gen<N>.so`) so the dynamic linker never aliases a
prior mapping, opens it with `RTLD_NOW | RTLD_LOCAL | RTLD_NODELETE` (`dlclose`
is absent from the crate), verifies all `64` bytes of `AbiStamp` before calling
`__dreamvm_dev_register`, binds `DevHostProxyAlloc` to the host's global
allocator, and commits BIF, Rustler NIF, resource-layout, service-layout,
import, and LiveView registrations atomically.

## Non-blocking `< 200 us` `dreamvm:code_info/0,1` scan

Calling `sys:get_state/2` during a hot reload can deadlock or time out on a
process blocked in a selective receive. Instead:

- Each BEAM scheduler publishes `cur_mod_pc`, `cur_mfa_packed`, a 64-bit
  2-hash call/catch stack module bloom (`frame_mod_bloom`), and the innermost
  cross-module caller (`parked_caller_mod_pc`) to `PidSlot` atomics when an
  actor parks.
- `PidSlotDirectory::lingering_processes_for_mod_id` scans `PidSlot` atomics
  lock-free across shards without locking `Actor` state or sending signals,
  resolving `CodeModule::source_location(pc)` from the `.beam` `"Line"` table
  so `dreamvm:code_info/1` and `dreamvm dev` report exact `{Pid, MFA, File,
  Line}` sites for stranded `old`-code loops.

## `SCM_RIGHTS` listener handoff (`dev_handoff.rs`)

In Topology B (Rust-outer `main.rs`), `dreamvm dev` binds two Unix-domain
sockets (`DREAMVM_DEV_REGISTER_SOCK` and `DREAMVM_DEV_HANDOFF_SOCK`).
`dreamvm_host_runtime::dev::take_or_bind_listener` uses `rustix::net::sendmsg`
and `recvmsg` (`ScmRights`, `100%` safe Rust) to register newly bound
`TcpListener`s with the supervisor and reclaim them in replacement child
generations after background `cargo build` completes, draining the predecessor
only after the new child adopts the socket.
