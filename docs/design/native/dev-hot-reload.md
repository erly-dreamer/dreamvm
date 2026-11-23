# Native dev hot-reload and polyglot development loop

Status: Current.

Governed by [ADR 0066](../../decisions/0066-dev-only-pinned-dlopen-reload-boundary.md)
and owned across Layer 8 ([`dreamvm-dev-reload`](../../crates/dreamvm-dev-reload.md))
and Layer 9 ([`dreamvm-cli`](../../crates/dreamvm-cli.md), `src/dev_cmd.rs`).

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
    CLI["dreamvm-cli (Layer 9: dev_cmd.rs)"] --> DEV["dreamvm-dev-reload (Layer 8)"]
    CLI --> HOST["dreamvm-host-runtime (Layer 8: code_info, dev_handoff)"]
    NAT["dreamvm-native (Layer 10: pub mod dev)"] --> HOST
    NAT --> DEV
    DEV --> EXEC["dreamvm-core-actor / dreamvm-core-exec (Layer 7: PidSlot atomics)"]
    DEV --> CODE["dreamvm-core-code (Layer 6: CodeServer dev hooks)"]
    DEV --> BIF["dreamvm-core-bif (Layer 5: DEV_BIF_TABLE)"]
    DEV --> RES["dreamvm-resources (Layer 5: layout & crate snapshots)"]
    RES --> HEAP["dreamvm-core-heap (Layer 5: ColdResourceTable layout_hash)"]
```

- `dreamvm-core-heap` (`cold_resources.rs`, Layer 5) owns `LayoutHasher`,
  `ResourceLayoutMeta { type_name, layout_hash, dylib_gen, size, align }`,
  `get_resource_arc_checked_layout`, and `get_erased_resource_arc_checked_layout`,
  refusing downcasts before `Any::downcast` whenever `layout_hash`, `size`, or
  `align` differs from the live handle's stored metadata.
- `dreamvm-resources` (Layer 5) stores sans-I/O layout metadata,
  `DevInnerReborrowFn<T>`, `ResourceReloadAction`, `ServiceReloadAction`, and
  `LoadedDevCrateInfo` so Layer 8 (`code_info.rs`) reads reload metrics without
  an upward dependency.
- `dreamvm-core-bif` (`registry.rs`, Layer 5) guards `DEV_BIF_TABLE` behind a
  relaxed/acquire `HAS_DEV_BIF_OVERRIDES` `AtomicBool` (`false` throughout
  production and test runs that load no dev `cdylib`). Overriding an existing
  linked `(M, F, A)` updates its static slot override in place so populated
  `BifIC` caches execute the new function pointer on the next call; newly added
  functions receive stable dynamic indices starting at `DEV_DYNAMIC_BIF_BASE`,
  while `CodeServer::bump_dev_epoch_and_module` clears negative `BifIC` entries.
- `dreamvm-rustler-shim` (`core_rustler/runtime.rs`) lifts the
  `predecessor_has_nif` upgrade rejection strictly when
  `(self.callbacks.dev_reload_enabled)()` is `true`, routes leaf `cdylib` NIF
  calls and `CoreErasedResource` allocations into the host's `ATTACHED_VM_HOSTS`
  domain, and reborrows unchanged-layout `ResourceArc<T>` payloads across
  `cdylib` `TypeId` SVH boundaries via `borrow_verified_dev_resource`.
- `dreamvm-dev-reload` (`src/dlopen_ffi.rs`, Layer 8, `< 150` lines) confines
  the single audited `#[allow(unsafe_code)]` module behind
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

`DevReloadRegistry::load_crate_generation` verifies the `64`-byte `"DRMDEV01"`
`AbiStamp` on disk before calling `dlopen`, copies each built library to a
unique path (`lib<crate>_gen<N>.so`) so the dynamic linker never aliases a
prior mapping, opens it with `RTLD_NOW | RTLD_LOCAL | RTLD_NODELETE` (`dlclose`
is absent from the crate), re-verifies `AbiStamp` via `dlsym` before calling
`__dreamvm_dev_register`, locks `DevHostProxyAlloc` onto the host's exported
allocator symbols on its very first allocation (`RTLD_DEFAULT`), and commits
BIF, Rustler NIF, resource-layout, service-layout, import, and LiveView
registrations atomically.

## Non-blocking `< 200 us` `dreamvm:code_info/0,1` scan

Calling `sys:get_state/2` during a hot reload can deadlock or time out on a
process blocked in a selective receive. Instead:

- Each BEAM scheduler publishes `cur_mod_pc`, `cur_mfa_packed`, a 64-bit
  2-hash call/catch stack module bloom (`frame_mod_bloom`), up to eight exact
  deduplicated parked caller module IDs (`parked_frame_mods` plus an overflow
  bit), and the innermost cross-module caller (`parked_caller_mod_pc`) to
  `PidSlot` atomics when an actor parks.
- `PidSlotDirectory::lingering_processes_for_mod_id` filters by
  `frame_mod_bloom` and confirms against `parked_frame_mods` so non-overflowing
  call stacks incur zero bloom false positives, resolving
  `CodeModule::source_location(pc)` from the `.beam` `"Line"` table so
  `dreamvm:code_info/1` and `dreamvm dev` report exact `{Pid, MFA, File, Line}`
  sites for stranded `old`-code loops.

## `SCM_RIGHTS` listener handoff (`dev_handoff.rs`)

In Topology B (Rust-outer `main.rs`), `dreamvm dev` binds two Unix-domain
sockets (`DREAMVM_DEV_REGISTER_SOCK` and `DREAMVM_DEV_HANDOFF_SOCK`).
`dreamvm_host_runtime::dev::take_or_bind_listener` uses `rustix::net::sendmsg`
and `recvmsg` (`ScmRights`, `100%` safe Rust, marking received descriptors
`FD_CLOEXEC` via `ioctl_fioclex`) to register newly bound `TcpListener`s with
the supervisor and reclaim them in replacement child generations after
background `cargo build` completes, draining the predecessor only after the new
child adopts the socket.
