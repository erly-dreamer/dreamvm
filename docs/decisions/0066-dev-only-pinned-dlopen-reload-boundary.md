# 0066: Dev-only pinned `dlopen` reload boundary

Status: Accepted
Amends: 0009, 0021, 0025
Date: 2026-11-23

## Context

DREAM's production assembly model (`dreamvm build`, ADR 0032) links native Rust
`#[bif]` functions, `#[resource]` types, `TypedGenServer` services, Rustler NIF
modules, and `dreamvm-liveview` templates statically into one safe executable
without a C `erl_nif` ABI (ADR 0025). That static link boundary eliminates ABI
skew and `dlclose` use-after-free bugs in shipped releases, but relinking the
entire host binary on every source save during interactive polyglot development
adds multi-second linker latency and drops live BEAM supervision, ETS, and
WebSocket state.

Developers editing Elixir, Gleam, Erlang, and Rust together in `dreamvm dev`
need sub-second in-process reloading of leaf Rust crates while preserving all
live VM state, without weakening `#![forbid(unsafe_code)]` across the micro-core
runtime (`dreamvm-core-*`), `dreamvm-cli`, `dreamvm-host-runtime`, or
`dreamvm-native`, and without shipping dynamic library loading in `--release`
artifacts.

## Decision

Introduce a dedicated Layer-8 crate, `dreamvm-dev-reload`, as the sole workspace
owner of development-time dynamic shared-library loading under ADR 0021's
necessary-FFI discipline:

1. **Isolated crate and non-release feature gate.** `dreamvm-dev-reload` sets
   `#![deny(unsafe_code)]` at the crate root and confines POSIX `dlopen` and
   `dlsym` to one audited `< 150`-line submodule (`dlopen_ffi.rs`) behind a
   Cargo feature (`dlopen`) enabled only for development builds (`dev-reload`).
   Ordinary `--release` builds omit `dlopen_ffi.rs` completely so production
   binaries carry zero `dlopen` or `dlsym` imports.
2. **Permanent `RTLD_NODELETE` pinning (`dlclose` forbidden).** Every development
   `cdylib` generation is loaded with `RTLD_NOW | RTLD_LOCAL | RTLD_NODELETE`
   from a generation-unique path (`lib<crate>_gen<N>.so` or `.dylib`).
   `dlclose` is never imported or called. Function pointers, static strings,
   vtables, `Drop` glue, and panic payloads produced by generation `N` remain
   mapped at stable virtual addresses for the life of the OS process, so
   in-flight dirty tasks, `Arc<T>` clones, and queued finalizers from older
   generations execute safely after generation `N + 1` becomes active.
3. **Pre-registration `64 B` `.dreamvm_abi_stamp` check.** Before invoking a
   leaf library's registration entrypoint, `dreamvm-dev-reload` resolves the
   `64`-byte `#[repr(C)]` `__DREAMVM_ABI_STAMP` value via `dlsym` and compares
   its magic header, `rustc` version and commit digest, target triple digest,
   `dreamvm-core-word` ABI layout digest, and profile flag digest byte-for-byte
   against the running host's stamp. Any mismatch aborts registration before a
   single instruction in the candidate library executes, leaving generation `N`
   active.
4. **C-ABI `DreamDevHostVtable` and unified host allocation.** Host registration
   and allocator forwarding cross the `cdylib` boundary exclusively through a
   versioned `#[repr(C)]` function-pointer table (`DreamDevHostVtable`), never
   through unstable Rust trait objects. Leaf `cdylib` shims route heap
   allocations through the host's allocator callbacks so cross-generation `Box`,
   `Vec`, `String`, and `Arc` values allocate and deallocate on the host's
   selected allocator and `OriginAlloc` accounting domain, and re-enter the
   host's thread-local VM and scheduler scopes on every call.
5. **Compile-time `layout_hash: u64` and `dylib_gen: u32` state survival.**
   `#[resource]`, `#[derive(Resource)]`, `#[rustler::resource_impl]`, and
   stateful `Service` declarations compute a deterministic `64`-bit compile-time
   `layout_hash` over canonical type identity, `size_of::<T>()`,
   `align_of::<T>()`, and field names, type tokens, and byte offsets
   (`offset_of!`). `ColdResourceTable` stores `(type_name, layout_hash,
   dylib_gen)` on each `ResourceEntry` separately from `ColdHandleId.generation`.
   When `layout_hash` is unchanged across `dylib_gen` `N -> N + 1`, live
   `ResourceArc<T>` / `CoreResource<T>` handles and running `Service` actors
   continue in place without restart or state loss. When `layout_hash` changes,
   `ColdResourceTable` refuses stale downcasts before `Any::downcast_ref` and
   returns `StaleDevResource { type_name, old_gen, new_gen }` (raised to BEAM as
   `{stale_dev_resource, TypeName, OldGen, NewGen}`), while `Service` instances
   either migrate serializable state at a quiescent turn boundary or restart
   cleanly through their supervisor.
6. **Dev-only Rustler `@on_load` re-bind.** Standard and release VMs preserve
   OTP's exact `{:error, {:upgrade, ...}}` refusal when reloading a module whose
   predecessor already committed `erlang:load_nif/2`. Only VMs that explicitly
   enable `dev_reload` treat a reloaded NIF wrapper module as an idempotent
   generational re-bind so editing Elixir or Erlang wrapper modules during
   `dreamvm dev` reloads cleanly.

## Consequences

- All seven `dreamvm-core-*` crates, `dreamvm-cli`, `dreamvm-host-runtime`, and
  `dreamvm-native` remain `100%` `#![forbid(unsafe_code)]`.
- Production `--release` builds and `dreamvm build` executables retain the exact
  static-link security and performance posture of ADR 0025 and ADR 0032.
- Leaf Rust edits in `dreamvm dev` hot-swap `CoreBifRegistry`, Rustler NIFs,
  `Service` callbacks, and `dreamvm-liveview` renderers in process while
  preserving live BEAM and Rust actor state whenever memory layout is unchanged,
  and turning layout edits into deterministic state migration, targeted child
  restarts, or typed `{stale_dev_resource, ...}` errors instead of undefined
  behavior.
- Memory occupied by superseded `.text` and `.rodata` segments in a long
  `dreamvm dev` session grows monotonically by a few tens of kilobytes per leaf
  Rust rebuild; `dreamvm:code_info/0` reports retained generations and total
  pinned bytes so developers can inspect session footprint at any time.
