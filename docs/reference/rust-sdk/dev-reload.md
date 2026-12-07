# Dev reload and listener handoff

**Stability: experimental.** These APIs support interactive local development
under `dreamvm dev` and may change before 1.0.

This page specifies the exact contracts for `VmConfig::enable_dev_reload`,
`dreamvm::dev`, compile-time `LAYOUT_HASH` survival,
`stale_dev_resource` errors, and `dreamvm:code_info/0,1` (`DreamVM.code_info/0,1`
in Elixir). For a step-by-step walkthrough, read
[Interactive development and hot reload](../../guides/dev-workflow-and-hot-reload.md)
first.

## Split between development and production

The workstation `dreamvm` CLI (`cargo install --path crates/dreamvm-cli`) keeps
`dreamvm dev` and dynamic native library reloading (`dlopen`) enabled out of the
box, while assembled production executables built by `dreamvm build` compile
dynamic `dlopen` reload out:

- `dreamvm build` links native crates statically into one self-contained
  executable without dynamic library loading.
- If `dreamvm-cli` is compiled manually without its default `force-dev-reload`
  feature in `--release` mode, invoking `dreamvm dev` exits with usage status
  `2`.
- `VmConfig::enable_dev_reload()` sets per-VM generational reload state on
  `CodeServer`. Outside `dreamvm dev`, `VmConfig::new()` leaves dev reload off
  so `@on_load` NIF upgrade behavior matches standard Erlang/OTP. Dynamic
  `dlopen` loading is strictly development-only on Unix with the `dev-reload`
  feature enabled, and is compiled in only on `debug_assertions` builds (unless
  `force-dev-reload` is explicitly enabled).

## Public Rust SDK surface

```no_run
use dreamvm::dev::{
    ResourceReloadAction, ServiceReloadAction, take_or_bind_listener,
};
use dreamvm::prelude::*;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let listener = take_or_bind_listener("127.0.0.1:4000")?;
    let vm = Vm::start_blocking(VmConfig::new().enable_dev_reload())?;
    let _ = listener.local_addr()?;
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    Ok(())
}
```

### `VmConfig::enable_dev_reload`

- Enables `CodeServer::is_dev_reload_enabled()` on the booted `Vm` (also
  enabled when `DREAMVM_DEV=1` is present in the host environment).
- Lets the VM call `#[bif]` functions and LiveViews from dynamically loaded
  crates. Other VMs in the same process do not see them.
- Permits idempotent `.beam` reloads of NIF wrapper modules whose native crate
  registered no explicit upgrade callback, rebinding module exports to the
  latest native generation. Without dev reload, `load_nif/2` returns
  `{:error, {:upgrade, ...}}` there, as in Erlang/OTP.

`dreamvm run` and `dreamvm test` load the project's Rust crates before the VM
boots and enable only the lookup of their functions and LiveViews. Reloading a
NIF wrapper module there still returns `{:error, {:upgrade, ...}}`.

### `dreamvm::dev::take_or_bind_listener`

`pub fn take_or_bind_listener<A: ToSocketAddrs>(addr: A) -> io::Result<TcpListener>`

- Resolves the first `SocketAddr` produced by `addr`.
- Under `dreamvm dev` on Unix, adopts an already-open `TcpListener` transferred
  over the development supervisor's local `SCM_RIGHTS` handoff channel when a
  held listener matches a fixed `ip:port` (or `:port` when `port != 0`; an
  ephemeral `:0` address binds fresh on each reload).
- Otherwise binds a fresh `TcpListener::bind(target)` and, when supervised by
  `dreamvm dev`, registers a duplicate file descriptor and bound `ip:port` label
  with the supervisor. Registration is best effort: the send result is not
  surfaced, and a listener that was never registered (or never claimed)
  requires a fresh bind in each generation. That bind can fail while the
  previous generation still owns the port, so clients may observe
  `ECONNREFUSED` across the swap. A claim acknowledgment confirms an inherited
  listener's adoption to the supervisor; a handoff the supervisor rejects
  leaves the previous generation serving.
- Outside `dreamvm dev`, behaves as an ordinary `TcpListener::bind` on the
  resolved address.
- Available in both default `full` and Rust-only `actors` builds.

## Compile-time `LAYOUT_HASH` and `dylib_gen` rules

`#[resource]`, `#[derive(Resource)]`, `#[rustler::resource_impl]`, and
`#[derive(Service)]` compute a deterministic 64-bit FNV-1a `LAYOUT_HASH` over:

1. the Rust type identifier and variant count;
2. `core::mem::size_of::<T>()` and `core::mem::align_of::<T>()` (for `'static`
   concrete types);
3. each field's name, canonical token-normalized type, and byte offset
   (`core::mem::offset_of!`); and
4. for an enum with explicit discriminants or variant-level `#[cfg]`, each
   variant's name, declaration index, and discriminant value hashed at its
   full declared width: the authored initializer is evaluated by the compiler
   in the declared integer representation (or `::core::primitive::isize`
   when none is declared, matching how Rust evaluates unannotated
   discriminant initializers),
   implicit numbering is tracked in the same type, and every variant's block
   is gated by that variant's own `cfg` so a disabled variant contributes
   neither a name nor a step. Editing a referenced discriminant constant
   therefore quarantines old generations even though the authored spelling is
   unchanged. The development source scanner hashes the authored token
   spellings (including `#[repr]`) and feeds them to the derive through the
   environment digest, so the two views cover each other.

The source scanner follows the library's module tree from its root file
(`[lib] path`, or `src/lib.rs`) the way `rustc` does. A type's digest covers
every local type reachable through its fields at any depth. Because the derive
looks the digest up by type name, types with the same name in different
modules share one digest, so an edit to either quarantines both. A module whose
file a `#[cfg_attr(..., path = "...")]` selects is scanned in every file it may
come from, and `include!("file.rs")` is followed. A module file the scanner
cannot read or parse, an `include!` whose path is not a string literal, or an
inline module whose directory depends on `cfg_attr` stops the build with its
location, since types it hides would escape the layout check.

The scanner reads source as written and does not expand macros. A type that a
user macro generates (from `macro_rules!` or a procedural macro) has no source
digest, so a change to its layout that keeps its size and alignment is not
detected, and a resource holding it can be preserved across the reload. After
changing a macro-generated type that a resource contains, restart
`dreamvm dev`.

### Native functions across generations

Crates are told apart by package name, so each Rust crate loaded from one
project needs its own. A second crate with a name already in use is refused and
the first keeps serving. After moving a crate to another directory, restart
`dreamvm dev`.

Each generation replaces the native functions its crate registered. A function
an earlier generation registered and the new one omits is removed: calls to it,
including from call sites that already ran it, continue in the module's Erlang
definition, as when a reloaded NIF library leaves a function to its Erlang
fallback. A public `#[bif]` that was already registered when its module's
`.beam` loaded replaces that function's Erlang code, so there is no fallback
to return to: such a function keeps its last native code until `dreamvm dev`
restarts, and the reload banner names it. `dreamvm:code_info/0` lists only the
modules and `#[beam_module]` imports of each crate's current generation.

Each resource slot in `ColdResourceTable` stores `ResourceLayoutMeta { type_name,
layout_hash, dylib_gen }` alongside, and strictly separate from, the table's
slot-recycling `ColdHandleId.generation`.

### Reentrant `#[bif(typed)]` functions across generations

Same-pid reentrant `#[bif(typed)]` functions (`Async`, `Fiber`, and `Thread`)
reload across `dylib_gen` generations under the same development-only rules:

- **Latest dispatch with pinned in-flight execution:** New BEAM calls
  (including cached call sites) dispatch to the latest loaded generation
  `N + 1`, while already-running `Async`, `Fiber`, and `Thread` invocations
  from generation `N` stay pinned to generation `N` and finish cleanly on its
  permanently mapped code.
- **Retirement back to Erlang fallback:** Removing a reentrant `#[bif(typed)]`
  function in generation `N + 1` retires its native entry and restores
  dispatch to the module's Erlang implementation (when the BEAM module was
  loaded with an Erlang definition rather than replaced at load time).
- **Quarantined resource handles across generations:** When a `#[resource]` or
  `#[derive(Resource)]` type's layout changes across generations `N -> N + 1`,
  in-flight generation `N` invocations retain access to their own generation
  `N` `Resource<T>` handles, while generation `N + 1` rejects stale generation
  `N` handles before downcasting: typed BEAM arguments fail decoding with
  `error:badarg`, and explicit `OwnedTerm::decode::<Resource<T>>()` calls
  receive `DecodeError::Resource(ResourceError::StaleDevResource { old_gen,
  new_gen, .. })`.

### Resource transition matrix

| Condition across `dylib_gen` `N -> N + 1` | `ResourceReloadAction` | Caller observation |
| --- | --- | --- |
| No prior generation recorded for the label, or the reload reused the current generation | `Preserved { label, layout_hash, new_gen }` | Handles from the recorded generation borrow `&T` directly without copying or restarting, subject to the usual per-access type and reborrow checks. |
| A prior generation differs from the loaded generation (a real `cdylib` reload quarantines even an unchanged layout, because new `TypeId`s across `dlopen` images must not be cross-cast) | `QuarantinedStale { label, old_gen, new_gen, old_hash, new_hash }` | Downcast is refused before `Any::downcast_ref`. Rust callers receive `ResourceError::StaleDevResource { type_name, old_gen, new_gen }` (or `DecodeError::Resource(ResourceError::StaleDevResource { .. })` from `OwnedTerm::decode`); reentrant `#[bif(typed)]` arguments raise `error:badarg`, and BEAM/NIF callers raise `error:{stale_dev_resource, TypeNameAtom, OldGen, NewGen}`. |

### Service transition matrix

| Condition across `dylib_gen` `N -> N + 1` | `ServiceReloadAction` |
| --- | --- |
| `old_hash == new_hash` | `KeepInPlace { service_name, layout_hash, new_gen }` |
| `old_hash != new_hash` and `#[service(migrate = true)]` | `MigrateAtTurnBoundary { service_name, old_gen, new_gen, old_hash, new_hash }` |
| `old_hash != new_hash` without migration | `RestartSupervisedChild { service_name, old_gen, new_gen }` |

## Pinned shared-library safety invariants

1. **64-byte `.dreamvm_abi_stamp` check before execution:** Every leaf dev
   `cdylib` exports a `64`-byte `AbiStamp` (`magic = "DRMDEV01"`,
   `format_version = 4` and `vtable_version = 5`, `rustc -vV` BLAKE3 digest, a
   build digest covering the target, profile, `dreamvm` SDK version, and the
   runtime's layout-relevant Cargo features, and a word/ABI layout BLAKE3
   digest covering core word types, the reentrant BIF ABI layout, and the
   layout revision of the per-VM state that Rustler NIFs share with the host).
   Any single-byte mismatch is rejected before loading or running
   `__dreamvm_dev_register`.
2. **Leaves match the host feature set:** `dreamvm dev` builds each leaf
   against exactly the host executable's runtime features. A leaf that enables
   fewer features is built with the host's set; a leaf that needs a feature the
   host lacks is rejected, with a message naming the host's features, before
   it registers anything.
3. **Permanent mapping (`RTLD_NODELETE`):** Loaded generations are mapped with
   `RTLD_NOW | RTLD_LOCAL | RTLD_NODELETE` and remain mapped for the duration of
   the development session. Active async futures, dirty NIF closures, fiber
   frames, reentrant `Thread` worker state, static string slices, and `Drop`
   vtables from prior generations stay valid until process exit. Each load maps
   a fresh copy of the library from a directory of its own process under the
   dev build's `generations` directory, so a rebuild or a second `dreamvm dev`
   on the same project never rewrites a file a running VM has mapped.
   `dreamvm dev` removes the copies of processes that have exited when it starts.
4. **Unified host allocator and vtable:** Leaf dev `cdylib`s route heap
   allocations, deallocations, and generation registration through the host's
   `DreamDevHostVtable` (version `5`), while reentrant BIF invocations receive
   a separate call-scoped host callback table across the boundary, preventing
   cross-allocator `free` mismatches when values cross threads or generations.

## `dreamvm:code_info/0,1` (`DreamVM.code_info/0,1`) contract

`dreamvm:code_info/0` (`DreamVM.code_info/0`) and `dreamvm:code_info/1`
(`DreamVM.code_info/1`) inspect code and reload state by reading published slot
and registry snapshots under short read locks; they do not send
`sys:get_state/2` messages. No wall-clock budget applies: the one-module detail
that reports `old` code takes each scheduler shard's slot-table read lock and
walks that shard's slots, so its cost scales with the shard count.

- `dreamvm:code_info()` returns a map with keys:
  - `dev_reload`: `true` or `false`
  - `dev_epoch`: non-negative integer incremented on dev reloads
  - `old_modules`: name-sorted list of loaded module atoms holding unpurged
    `old` code
  - `native_crates`: list of `#{name => binary(), generation => integer(),
    retained_generations => integer(), pinned_bytes => integer(), modules =>
    [binary()]}`
  - `resource_layouts`: list of `#{name => atom(), generation => integer(),
    layout_hash => integer()}`
  - `stale_resources`: count of live cold resource handles whose `layout_hash`
    differs from the latest registered layout for their label
  - `dangling_imports`: list of `#{module => binary(), function => binary(),
    arity => integer()}` whose target module is loaded without exporting that
    function
- `dreamvm:code_info(Target)` accepts a module atom or crate name (atom or
  UTF-8 binary):
  - For a loaded BEAM module, returns `#{kind => beam_module, module => atom(),
    has_current => boolean(), has_old_code => boolean(), lingering_pids =>
    [pid()], lingering_sites => [#{pid => pid(), mfa => {atom(), atom(),
    integer()} | undefined, file => binary() | undefined, line => integer(),
    direct_active => boolean()}]}`.
  - For a loaded dev Rust crate, returns `#{kind => native_crate, name =>
    binary(), generation => integer(), retained_generations => integer(),
    pinned_bytes => integer(), modules => [binary()]}`.
  - Returns `undefined` when no loaded module or dev crate matches `Target`.
  - Raises `error:badarg` when `Target` is neither an atom nor a binary.
