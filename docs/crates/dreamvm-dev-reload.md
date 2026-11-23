# `dreamvm-dev-reload`

Layer: 8 (`crates/xtask/src/check_layers.rs`).

## Purpose

`dreamvm-dev-reload` owns DREAM's development-only hot-reload boundary for leaf
Rust crates (`#[bif]`, `#[rustler::nif]`, `#[resource]`, `TypedGenServer`
services, and `dreamvm-liveview` views) alongside listener-descriptor handoff
for outer Rust binary rebuilds.

Production releases (`dreamvm build` and `--release` artifacts without
`force-dev-reload`) compile out dynamic library loading completely so shipped
binaries keep DREAM's static-link posture ([ADR 0025](../decisions/0025-rust-native-nif-boundary.md),
[ADR 0066](../decisions/0066-dev-only-pinned-dlopen-reload-boundary.md)).

## Scope

- **64-byte ABI stamp (`AbiStamp`).** `#[repr(C, align(8))]` `64`-byte stamp
  packing `"DRMDEV01"` magic, stamp format version, `rustc` version and commit
  digest, target triple digest, `dreamvm-core-word` word/header layout digest,
  and build profile flags digest. Verified on disk before `dlopen` and
  byte-for-byte via `dlsym` before any symbol in a candidate `cdylib` executes.
- **Versioned C-ABI host vtable (`DreamDevHostVtable`).** `#[repr(C)]` callback
  table passed to `extern "C" fn __dreamvm_dev_register(*const DreamDevHostVtable) -> i32`.
  Bridges host global allocation (`alloc`, `dealloc`, `realloc`, `alloc_zeroed`,
  resolved lazily on first allocation via `RTLD_DEFAULT` so pre-registration and
  post-registration heap blocks never split across allocators) so heap values
  created inside a reloaded `cdylib` share the host allocator and `OriginAlloc`
  accounting, and submits generational `#[bif]`, Rustler NIF and resource
  initializers, `ResourceLayoutMeta` descriptors, `Service` factories,
  `BeamImportRegistration` entries, and `LiveView` descriptors.
- **Pinned POSIX loader (`dlopen_ffi`, `#[cfg(all(unix, feature = "dev-reload", any(debug_assertions, feature = "force-dev-reload")))]`).**
  The single `< 150`-line `#[allow(unsafe_code)]` submodule in this crate.
  Copies each compiled artifact to an immutable generation path
  (`lib<crate>_gen<N>.so` or `.dylib`), loads it with
  `RTLD_NOW | RTLD_LOCAL | RTLD_NODELETE`, verifies `__DREAMVM_ABI_STAMP`,
  invokes `__dreamvm_dev_register`, and provides `borrow_verified_dev_resource`
  so unchanged-layout `Arc` resource payloads borrow across `cdylib` `TypeId`
  SVH changes after verifying `dylib_gen > 0`, `type_name`, `layout_hash`,
  `size_of::<T>()`, and `align_of::<T>()`. `dlclose` is permanently forbidden so
  function pointers, vtables, `Drop` glue, and static strings from every prior
  generation remain valid for the process lifetime.
- **Generational registry and layout-hash survival (`DevReloadRegistry`).**
  Tracks monotonic `dylib_gen: u32` per leaf crate, updates `CoreBifRegistry`
  dynamic dispatch slots, bumps `CodeServer` module and VM epochs so `BifIC` and
  `ExportIC` caches re-resolve on the next turn, records `(type_name,
  layout_hash, dylib_gen, size, align)` changes across generations, and computes
  reload migration or supervised-restart plans when a `Service` or `Resource`
  layout hash changes.
- **Zero-config Rustler and leaf `cdylib` builder (`builder`).** Discovers
  `native/*/Cargo.toml` or workspace leaf Rust crates, inspects foreign `.so`
  and `.dylib` binaries for `RustlerPrecompiled` symbols so precompiled Hex
  packages receive an actionable `:force_build` diagnostic, runs a multi-pass
  transitive AST fixpoint across crate structs and enums to stamp deterministic
  layout signatures, and builds incremental dev `cdylib` artifacts under
  `$CARGO_TARGET_DIR/dream-dev-rustler/` with `rustler` patched to
  `dreamvm-rustler-shim`.
- **Zero-downtime listener FD handoff (`listener_handoff`).** Safe `rustix` /
  `std::os::fd` helpers implementing `LISTEN_FDS` and Unix-domain `SCM_RIGHTS`
  socket inheritance (`take_or_bind_tcp_listener`) so outer Rust host rebuilds
  in `dreamvm dev` transfer bound listening sockets from generation `N` to
  generation `N + 1` without dropping queued TCP connections.

## Out of scope

- **Production dynamic NIF loading or C `erl_nif` ABI emulation.** Declined
  permanently by [ADR 0025](../decisions/0025-rust-native-nif-boundary.md).
- **Unloading native shared libraries (`dlclose`).** Forbidden by
  [ADR 0066](../decisions/0066-dev-only-pinned-dlopen-reload-boundary.md); OS
  process exit reclaims pinned code pages.
- **CLI watcher loop, terminal keybindings, and browser overlay serving.** Owned
  by [`dreamvm-cli`](dreamvm-cli.md) (`dev_cmd`).

## Runtime stance

`#![deny(unsafe_code)]` at crate root; every module except `dlopen_ffi.rs`
carries `#![forbid(unsafe_code)]`. `dlopen_ffi.rs` (`< 150` lines) is compiled
only when `feature = "dev-reload"` is enabled alongside `debug_assertions` or
`feature = "force-dev-reload"` on Unix targets.

## Verification

```console
cargo nextest run -p dreamvm-dev-reload
cargo clippy -p dreamvm-dev-reload --release -- -D warnings
```

Tests cover byte-level `AbiStamp` mismatch rejection before entrypoint
execution, static source and symbol verification that `dlclose` is absent,
multi-generation `RTLD_NODELETE` BIF/NIF hot-swapping, cross-thread allocator
forwarding, `layout_hash` survival versus `StaleDevResource` refusal,
`RustlerPrecompiled` binary detection, and `LISTEN_FDS` / `SCM_RIGHTS` TCP
listener handoff.
