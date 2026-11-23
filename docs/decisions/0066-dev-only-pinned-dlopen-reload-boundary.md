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
   `dlsym` to one audited `< 150`-line submodule (`dlopen_ffi.rs`) behind
   `feature = "dev-reload"` gated on `debug_assertions` (or test-only
   `force-dev-reload`). Ordinary `--release` builds omit `dlopen_ffi.rs`
   completely so production binaries carry zero `dlopen` or `dlsym` imports.
2. **Permanent `RTLD_NODELETE` pinning (`dlclose` forbidden).** Every development
   `cdylib` generation is loaded with `RTLD_NOW | RTLD_LOCAL | RTLD_NODELETE`
   from a generation-unique path (`lib<crate>_gen<N>.so` or `.dylib`).
   `dlclose` is never imported or called. Function pointers, static strings,
   vtables, `Drop` glue, and panic payloads produced by generation `N` remain
   mapped at stable virtual addresses for the life of the OS process, so
   in-flight dirty tasks, `Arc<T>` clones, and queued finalizers from older
   generations execute safely after generation `N + 1` becomes active.
3. **Pre-`dlopen` and pre-registration `64 B` `.dreamvm_abi_stamp` check.**
   Before calling `dlopen`, `dreamvm-dev-reload` scans the on-disk shared
   library bytes for the `64`-byte `"DRMDEV01"` `AbiStamp` and rejects corrupted
   or mismatched files before dynamic-linker initialization runs. After
   `dlopen`, it resolves `__DREAMVM_ABI_STAMP` via `dlsym` and re-verifies the
   `rustc` version and commit digest, target triple digest, `dreamvm-core-word`
   ABI layout digest, and profile flag digest byte-for-byte before invoking
   `__dreamvm_dev_register`, leaving generation `N` active on any mismatch.
4. **C-ABI `DreamDevHostVtable` and unified one-backend host allocation.** Host
   registration and allocator forwarding cross the `cdylib` boundary exclusively
   through a versioned `#[repr(C)]` function-pointer table
   (`DreamDevHostVtable`), never through unstable Rust trait objects. Host
   builds export `__dreamvm_dev_host_{alloc,dealloc,alloc_zeroed,realloc}`, and
   `DevHostProxyAlloc` resolves those symbols lazily via `RTLD_DEFAULT` on the
   very first allocation (including `.init_array` link-time constructors before
   `__dreamvm_dev_register`) and locks in one backend for the lifetime of the
   `cdylib` so heap blocks never split across allocators. Leaf `cdylib` calls
   re-enter the host's thread-local VM and resource domains on every call.
5. **Compile-time `layout_hash: u64`, `dylib_gen: u32`, and verified cross-`cdylib`
   reborrowing.** `#[resource]`, `#[derive(Resource)]`,
   `#[rustler::resource_impl]`, and stateful `Service` declarations compute a
   deterministic `64`-bit compile-time `layout_hash` over canonical type
   identity, `size_of::<T>()`, `align_of::<T>()`, field names and type tokens,
   and a transitive AST fixpoint over nested local structs and enums.
   `ColdResourceTable` stores `(type_name, layout_hash, dylib_gen, size, align)`
   on each `ResourceEntry` separately from `ColdHandleId.generation`. Because
   `rustc` mixes crate SVH disambiguators into `TypeId::of::<T>()` across
   separate `cdylib` compilations, `borrow_verified_dev_resource::<T>` inside
   `dlopen_ffi.rs` first attempts `Any::downcast_ref::<T>()` and, on cross-`cdylib`
   `TypeId` miss, verifies `dylib_gen > 0`, `type_name`, `layout_hash != 0`,
   `size_of::<T>()`, and `align_of::<T>()` before borrowing the `RTLD_NODELETE`-pinned
   `Arc` payload. When `layout_hash` changes, `ColdResourceTable` refuses stale
   accesses before `Any::downcast_ref` and returns `StaleDevResource {
   type_name, old_gen, new_gen }` (raised to BEAM as `{stale_dev_resource,
   TypeName, OldGen, NewGen}`), while `Service` instances either migrate
   serializable state at a quiescent turn boundary or restart cleanly through
   their supervisor.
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
