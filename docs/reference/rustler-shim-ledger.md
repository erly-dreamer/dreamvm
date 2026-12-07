# Rustler shim compatibility surface ledger

This reference maps the Rustler 0.37.4 compatibility surface against what
DREAM's `rustler`-named source shim delivers. See
[Keeping supported Rustler source](rust-sdk/rustler-functions.md) for the
usage guide and `dreamvm-rustler-shim` rustdoc for crate-level API details.

**Scope and version policy:** DREAM compiles Rustler 0.37.4 crates directly
into the executable against its Rust-native boundary, keeping the C `erl_nif`
ABI and handleless `OwnedEnv` model permanently out of scope. Supported
coverage spans values, codec derives, `serde`, `BigInt`, normal and dirty NIFs,
`init!` load transactions, `ResourceArc`, safe resource binaries, monitors,
destructors, and VM-local ETF recovery. Rustler `Env` does not expose
DREAM-native same-pid BEAM calls (see [Process homes](rust-sdk/process-homes.md)
for that separate contract). Upgrading past 0.37.4 requires updating the shim
crate, feature graph, generated entry, ledger, public guidance, and oracle
together.

## Audit authority and status language

The stock OTP oracle (`acceptance/rustler_oracle/`) pins crates.io `rustler`
0.37.4 (`875c8fe8...`) and `rustler_codegen` 0.37.4 (`afb5848e...`), plus the
unchanged `rustler_logger` 0.4.3 dependency proof (`rustler_logger`,
`rustler_logger_macro`, `scoped_thread_local` 1.0.0, `proc_macro_tools` 0.1.17).
File and line citations below reference those exact upstream sources.

External consumer and compile-fail tests verify module activation, generation
isolation across reloads and multiple in-process VMs, dirty run-to-completion
across caller exit, load-callback rollback on veto or panic, and compile-time
rejection of raw C modules and handleless environments. These are correctness
boundaries for trusted in-process Rust, not an OS sandbox.

The ledger uses three status terms:

- **supported**: the upstream source shape compiles unchanged and the
  stock-BEAM/shimmed-DREAM oracle checks the observable behavior;
- **partial / design-gated**: some spelling or behavior works, but the complete
  upstream contract is not yet differentially proven; and
- **permanently declined**: DREAM will not implement that semantic model; the
  shim enforces a compile-time error and documents the source migration.

Every row carries a terminal classification; a single method proof does not
upgrade an entire module or trait family.

## Public module and root topology

Upstream's root topology is defined by `rustler/src/lib.rs:26-86`; the type
submodules and aliases are defined by `rustler/src/types/mod.rs:4-52`. DREAM
exposes the itemized high-level root plus upstream-shaped `dynamic`, `env`,
`error`, `return`, `schedule`, `serde`, `thread`, and `types` paths where this
ledger marks their contents supported. Source using a permanently declined raw
path fails rather than finding an approximate replacement. `__private` is
generated-code glue, not an application API: it exposes only the exact
registration, dispatch, dirty-call, and load types emitted by the macros rather
than whole DREAM implementation crates. Its raw `Term` type and full `EnvOps`
trait are nevertheless technically reachable because generated external
inventory callbacks must use DREAM's exact function-pointer signatures. Those
doc-hidden names are unsupported for application code. Methods travel with
types and trait operations travel with traits, so every public `Term`
constructor and every `EnvOps` operation is technically nameable through this
ABI; only a DREAM-created dispatch call supplies a live VM dispatch context. The
`NifExternalTermDecoder`,
`NifReferenceMint`, and `NifCallProcessEnv` trait names are likewise reachable
only through the doc-hidden generated ABI because `init!` callback function
pointers must name them. Application code can name or implement those traits,
but it cannot install or obtain DREAM's real capability; only runtime dispatch
supplies the exact caller/VM implementation to generated callbacks. Other
implementation types and code-server handles are not re-exported. Removing
even these generated signature names requires a registration-ABI redesign
around an opaque trampoline, not another facade-only re-export pass.

| Upstream path or root alias | Current state | Exact current read |
| --- | --- | --- |
| `rustler::{init, nif}` | **supported high-level source profile** | The macros are root re-exports. Normal and dirty `#[nif]` argument, semantic return, and panic conversion are implemented through per-call arenas. `init!` supports registration and its optional load callback transaction; dirty VM capabilities cover atoms, references, portable and same-VM local ETF, narrow process operations, and exact-generation resources. Type-specific representation caveats and permanent boundaries remain itemized under `Term` and `Env`; they do not make the macro grammar partial. |
| `rustler::atoms!` | **supported with the Atom representation caveat** | The exact attributed-expression grammar, trailing comma, declaration-order evaluation, one shared lazy cache, Latin-1/255-codepoint validation, panic timing, and retry after failed initialization are stock/shim checked. Accessors return DREAM's `Clone`, non-`Copy` Atom representation described below. Upstream: `rustler/src/types/atom.rs:201-242`. |
| `rustler::{NifException, NifMap, NifRecord, NifStruct, NifTaggedEnum, NifTuple, NifUnitEnum, NifUntaggedEnum}` | **supported** | All eight codec derives are root re-exports with Rustler 0.37.4 shapes, directional selection, generic/lifetime bounds, and compile diagnostics. Upstream: `rustler/src/lib.rs:75-78` and `rustler_codegen/src/lib.rs:56-458`. |
| `rustler::resource_impl` | **supported high-level profile** | Concrete implementations support `register`, `name`, callback-presence constants, link inventory, normal/dirty `ResourceArc` values/codecs, safe resource binaries, scheduler-owned destructors, and scheduler-owned process-down callbacks. Both registration paths propagate the final constants, and explicit `false` overrides a method. Raw C resource entry points remain declined. Upstream: `rustler/src/lib.rs:75-78` and `rustler_codegen/src/resource_impl.rs:6-80`. |
| `rustler::{Atom, Binary, OwnedBinary, BigInt, LocalPid, Reference}` | **supported as itemized** | The safe constructors, codecs, NIF paths, and representation caveats are classified by type below. `Reference::in_env` has Rustler's generic destination lifetime and checked same-callback behavior. Its distinct-owner branch is classified with the permanently declined handleless environment family. Raw constructors and C conversions remain declined. |
| `rustler::TermType` | **supported** | The root re-export, `dynamic` module path, exact variants, `get_type`, and predicates are differential-checked. As in default Rustler 0.37.4, a partial bitstring has type `Binary` while `is_binary` is false. Upstream: `rustler/src/lib.rs:52-54` and `rustler/src/dynamic.rs:9-118`. |
| `rustler::Term` | **supported for the call-scoped high-level profile** | The invariant, `Copy`, arena-backed `Term<'call>` supports arguments/returns, `get_env`, lifetime-generic same-arena `in_env`, inspection, collection/binary helpers, option-free ETF encoding, VM-local internal hashing, and exact portable `phash2`. Dirty argv is detached on the scheduler and rehydrated in one worker arena; the selected completion is detached before handoff back. DREAM exposes no independently owned Rustler environment, so a mismatched callback arena panics and the unreachable copy branch is classified with `OwnedEnv`. Application-created thread-transfer shapes and raw C handles remain absent or declined. `Debug` and internal hash values are implementation diagnostics; DREAM exact-tiebreaks ordering where ERTS coercing comparison ties unlike exact equality. Upstream: `rustler/src/term.rs:15-167` plus extension impls in `rustler/src/types/*` and `rustler/src/dynamic.rs`. |
| `rustler::Env` | **supported for the checked VM-local ETF profile** | A first-position normal `Env<'call>` carries the live timeslice, call-arena, and process capabilities. `schedule::consume_timeslice`, `pid`, `make_ref`, `error_tuple`, Latin-1 atom intern/existing lookup, local-pid validation/liveness, `whereis_pid`, `send`, portable safe/trusted ETF decoding, cross-lifetime equality for the checked call identity, and `Term::get_env` are supported. Initialization adds registration and a private arena bound to the real `load_nif/2` caller, with caller/local-pid, atom, reference, process-query/send, portable-ETF, Serde, and same-VM resource-binary capabilities. Dirty Env carries a no-op timeslice, worker-local arena, the caller/local-pid domain, narrow scheduler reads for liveness and `whereis_pid`, a distinct local-pid send effect, and borrowed exact-VM plus exact-generation capabilities for atoms, references, portable ETF, resource codecs, and resource binaries. Destructor and resource-down Envs have no caller/timeslice but support references, portable ETF, local liveness/name lookup, and no-sender local send. Resource monitoring is operational. Safe/trusted decoding accepts portable ETF and validated same-VM `LOCAL_EXT`; live resource magic references recover through direct ETF, textual references, and generic distribution re-encoding without making bytes or text owners. Distinct-owner term/reference movement and raw `new`/`as_c_arg` forms are declined. Upstream: `rustler/src/env.rs:29-185`, `rustler/src/types/local_pid.rs:66-89`, `rustler/src/types/reference.rs:59-63`, and `rustler/src/resource/{arc,registration}.rs`. |
| `rustler::{Decoder, Encoder}` | **supported for implemented codec families and application impls** | The exact root traits run normal and dirty NIF argument/return conversion over one call arena and are also available inside the module-load callback's private arena. Dirty codecs stay within the arena; atom-dependent codecs use the dirty call's exact-VM handoff, process codecs its calling-process handoff, and `ResourceArc` its resource handoff. Initialization uses the bounded real-caller/VM capability for atom and local-pid codecs. Ordinary Rustler-local codecs and all eight generated derives are present; feature modules remain. Upstream: `rustler/src/types/mod.rs:47-185`. |
| `rustler::{ErlOption, ListIterator}` | **supported** | Root aliases, codecs, standard conversions/traits, and exact list iteration behavior are present and differential-checked. Upstream: `rustler/src/types/{erlang_option,list}.rs`. |
| `rustler::NewBinary` | **supported for normal and dirty calls** | The root alias and `types::binary::NewBinary` path provide the upstream mutable slice, deref, and consuming `Binary`/`Term` conversions. The three-leg oracle covers mutation and zero length. DREAM zero-initializes and currently copies completed nonempty bytes at freeze time; neither behavior is a portable Rustler promise. Upstream: `rustler/src/types/binary.rs:478-532`. |
| `rustler::MapIterator` | **supported for normal and dirty calls** | The root alias and `types::map::MapIterator` path provide Rustler 0.37.4's constructor, decoder, forward iterator, and double-ended cursor laws. DREAM eagerly snapshots O(map size) pairs. OTP leaves pair order unspecified, so the oracle checks content and within-instance forward/reverse behavior without comparing raw stock/DREAM order. Upstream: `rustler/src/types/map.rs:281-345`. |
| `rustler::{Monitor, Resource, ResourceArc, ResourceInitError}` | **supported high-level profile** | Normal/dirty `ResourceArc` construction, `From`/`Clone`/`Deref`, stable reference encoding, owned and borrowed decoding, `Term::try_get_resource`, and safe `make_binary` (enforcing the stricter `for<'a> FnOnce(&'a T) -> &'a [u8]` bound so closures cannot return non-resource local slices) are supported with exact VM/generation/type leases. Retained resource binaries decode like opaque resource references; copied small views, `binary:copy`, and ETF materialization lose that identity. Dirty transport retains the exact generation and owner through completion. `Resource` registration propagates callback-presence constants. Custom destructors, process-down callbacks, and ordinary Drop run as bounded scheduler work with exact-generation callback authority. `ResourceArc::monitor/demonitor` and the matching Env methods use operational, copyable, exact-VM `Monitor` tokens. ERTS has a checked-build assertion and no defined supported allocation behavior in load/upgrade contexts; DREAM vetoes `ResourceArc::new` inside a `load` callback rather than queueing this as compatibility work. Unchecked and raw C helpers remain declined. Upstream: `rustler/src/lib.rs:49-50`, `rustler/src/resource/monitor.rs:3-30`, `rustler/src/resource/traits.rs:24-63`, `rustler/src/resource/arc.rs:16-260`, and `rustler/src/resource/error.rs:1-8`; OTP: `erts/emulator/beam/erl_nif.c::{enif_alloc_resource,enif_make_resource_binary,enif_get_resource}`. |
| `rustler::{SchedulerFlags, Error, Return, NifResult}` | **supported for the checked normal and dirty call surface** | `SchedulerFlags` is present at the root and through `schedule` with exact values `Normal = 0`, `DirtyCpu = 1`, and `DirtyIo = 2`. `Error`, `Return<'a>`, and `NifResult` have exact checked normal and dirty outcomes, including all five `Error` variants and atom-bearing payloads through the dirty exact-VM capability. Sources: `rustler/src/{schedule,error,return}.rs`. |
| `rustler::{OwnedEnv, spawn, JobSpawner, ThreadSpawner}` | **permanently declined** | These names implement the handleless process-independent environment and arbitrary-thread send model. Migrate to explicit `Vm`/`Node`/`ProcessHandle` ownership and canonical `OwnedTerm` values. Upstream: `rustler/src/env.rs:204-350` and `rustler/src/thread.rs:7-70`. |
| `rustler::{EnifAllocator, Nif}` | **permanently declined** as direct API | Both are C-entry/ERTS infrastructure rather than the high-level source model. Use Rust's allocator and `#[nif]`/`init!`; do not construct raw NIF entries. Upstream: `rustler/src/alloc.rs:1-52` and `rustler/src/nif.rs:1-27`. |
| `rustler::types` | **supported for the itemized safe high-level profile** | Safe aliases for `Atom`, `Binary`, `Decoder`, `Encoder`, `ErlOption`, `ListIterator`, `LocalPid`, `MapIterator`, `NewBinary`, `OwnedBinary`, and `Reference` are present; feature-enabled builds add `BigInt`. The shipped codec paths include `atom`, `big_int`, `binary`, `elixir_struct`, `erlang_option`, `i128`, `list`, `local_pid`, `map`, `path`, `primitive`, `reference`, `string`, `truthy`, and `tuple`. Feature, resource, distinct-owner environment, and deliberately declined raw paths remain separately classified. Upstream: `rustler/src/types/mod.rs:4-52`. |
| `rustler::dynamic` and ordinary safe module paths | **supported for shipped items** | Inspection and ordinary type paths are present. `env::Env`, `error::Error`, and `return::Return` now match the upstream aliases, while the unshipped `Env` verbs and associated types remain gated by their behavioral rows. Sources: `rustler/src/lib.rs:52-67` and `rustler/src/types/*`. |
| `rustler::schedule` | **supported** | `SchedulerFlags` has exact upstream discriminants through both the module and root alias; `consume_timeslice` has the checked behavior described below. Upstream: `rustler/src/schedule.rs:5-14`. |
| `rustler::thread` | **supported query with a permanently declined worker family** | `is_scheduler_thread` is present and checked true in normal, DirtyCpu, DirtyIo, and module-load callback contexts and false on unmanaged/direct off-slot calls. `spawn`, `JobSpawner`, and `ThreadSpawner` remain permanently declined with the handleless worker-send model. Upstream: `rustler/src/thread.rs:7-70`. |
| `rustler::serde` and root `SerdeTerm` | **supported for normal, dirty, and initialization Envs** | The feature-gated module exports `atoms`, `from_term`, `to_term`, `Deserializer`, `Serializer`, and its exact `Error`; root `SerdeTerm<T>` preserves upstream's transparent codec and panic behavior. The stock/shim probe covers borrowed text, structs, all enum variant shapes, maps, options, sequences, non-finite-float rejection, atom-independent and atom-bearing dirty values, and an atom-bearing initialization `Result` round trip. A shim unit test covers a plain map decoded from an Elixir struct omitting the `__struct__` key, as Rustler's does. Upstream: `rustler/src/lib.rs:80-84` and `rustler/src/serde/{mod,de,ser,error,atoms,util}.rs`. |
| `rustler::{wrapper, codegen_runtime, sys}` | **permanently declined** as application API | These public or doc-hidden modules expose `NIF_TERM`, `NIF_ENV`, `ErlNif*`, `enif_*`, dynamic symbols, and raw return machinery. The shim's macros may use private DREAM glue, but it will not reproduce the C ABI. Upstream: `rustler/src/lib.rs:26-30,86`, `rustler/src/wrapper.rs`, `rustler/src/codegen_runtime.rs`, and `rustler/src/sys.rs`. |

The `resource` and `nif` modules themselves are private upstream; their selected
items are re-exported at the root. `Registration` is reachable only through
the doc-hidden `codegen_runtime::ResourceRegistration` alias. DREAM need not
make private upstream modules public while implementing their root contracts.

## Unchanged dependency proofs

`rustler_logger` 0.4.3 is the first checked crates.io dependency above the
Rustler facade. Its published source depends on Rustler `^0.37.1` plus
`rustler_logger_macro` 0.4.3 and `scoped_thread_local` 1.x. The checked
ported-NIF source uses its unchanged `#[log_to_elixir]` attribute and `info!`
macro. That path installs a scoped call `Env`, creates atom-keyed metadata and
a map, resolves `logger_proxy`, checks its `LocalPid` liveness, and sends the
five-element Elixir log tuple. The Elixir probe traces the tuple received by
the proxy and normalizes file/line/column values before the stock/shim ETF
comparison.

This is a bounded dependency proof, not a certification of arbitrary Rustler
crates or even every `rustler_logger` path. The fixture deliberately does not
call `rustler_logger::log_init()`, whose only current effect is replacing
Rust's process-global panic hook. The proof also required the shim's
domain-bearing, non-`Copy` `LocalPid::is_alive` receiver to borrow rather than
consume the value. The exact published source
(`rustler_logger/src/message.rs:198-217`) obtains the pid, calls the upstream
by-value method, and then borrows that same pid for `Env::send`; this works
because upstream `LocalPid` is `Copy`
(`rustler/src/types/local_pid.rs:7-25`). DREAM cannot make its pid `Copy`
without discarding the owned canonical node atom and originating-VM domain
token that enforce cross-VM rejection. Borrowing instead keeps ordinary
method-call source compatible: both `pid.is_alive(env)` and
`(&pid).is_alive(env)` compile on stock Rustler and DREAM, and the unchanged
dependency proves the reuse case. Direct by-value UFCS
(`LocalPid::is_alive(pid, env)`) and taking `LocalPid::is_alive` as a function
item with an explicitly by-value function-pointer type are not signature
compatible; those uncommon forms are named migration edges rather than reasons
to weaken DREAM's pid identity.

## Macro and attribute matrix

The exact procedural-macro exports are in `rustler_codegen/src/lib.rs:56-458`.
Derive-wide `#[rustler(encode)]` and `#[rustler(decode)]` selection defaults to
both when neither appears (`rustler_codegen/src/context.rs:25-38,164-205`).

| Surface | Upstream contract | Current state |
| --- | --- | --- |
| `#[rustler::nif]` | Options are `name = "..."` and `schedule` set to one of `Normal`, `DirtyCpu`, or `DirtyIo`; repeated values are overwritten by the final value; the final export name is non-control ASCII; a path type whose final segment is `Env` is accepted only as the first parameter and removed from BEAM arity. The macro decodes arguments, catches panics, and dispatches through semantic `NifReturnable`. Source: `rustler_codegen/src/nif.rs:11-218` and `rustler/src/codegen_runtime.rs:24-142`. | **supported for the itemized high-level type profile.** Normal calls use one raw-term Env pole. Dirty calls transport detached argv, create one worker-local Env arena, and borrow call-bounded exact-VM, exact loaded-resource, read-only process-query, and separate local-pid send capabilities. Both decode every argument through Rustler's `Decoder` and dispatch ordinary values, aliases, `NifResult`, `OwnedBinary`, application codecs, resources, and `Return` semantically. One boundary maps decode/body/encode/completion panic to exact `nif_panicked`. Option parsing, final-name validation, first-`Env` arity, normal/dirty selection, recursive dirty `Atom`/`LocalPid`, dirty resources/send, and all dirty `Error` outcomes are checked. Type-specific semantics remain named by their own rows. |
| `rustler::init!` | First input is any `syn::Lit`; the common contract is a module string, optionally followed by the deprecated explicit function array and assignment options. The first `load = callback` is used; generated init registers all collected resources before invoking `fn(Env, Term) -> bool`; unknown assignments are parsed then ignored upstream. Source: `rustler_codegen/src/init.rs:8-142`. | **supported with loud diagnostic caveats.** DREAM accepts a string module, optional deprecated array with the upstream warning, and the first `load = callback`. Automatic registration precedes one callback with exact load info, a live timeslice, and a private process Env bound to the real `load_nif/2` caller. Caller/local-pid codecs and liveness, atoms, references, `whereis_pid`, `send`, `error_tuple`, portable ETF, and atom-bearing Serde are checked. False, panic, conflict, the registration cap, or an attempted resource allocation rolls staged registration back; already-performed BEAM side effects remain. Unknown assignments, malformed tails, and non-string modules are rejected rather than silently ignored. Normal-call resource values are supported; DREAM safely vetoes its load callback when allocation is attempted. |
| `rustler::atoms!` | Accepts attributed identifiers with optional arbitrary string expressions, optional trailing comma; lazily initializes every sibling in one `OwnedEnv`, then returns `Copy` `Atom`s. Source: `rustler/src/types/atom.rs:201-242`. | **supported with a representation caveat.** DREAM uses env-free canonical atoms, but preserves expression evaluation once and in declaration order, shared caching, Latin-1/255-codepoint validation, panic timing, and whole-initializer retry. Accessors return the shim's deliberately `Clone`, non-`Copy` Atom. Focused tests and the stock/shim probe cover both success and failed initialization. |
| `#[derive(NifMap)]` | Named or unit struct fields map to atom keys; fieldless structs encode `%{}` and accept any term on decode; `#[rustler(encode)]`/`decode` may select one direction. Source: `rustler_codegen/src/map.rs:8-128` and `rustler_codegen/src/context.rs:25-38`. | **supported.** Generic/lifetime bounds, raw identifiers, extra-key normalization, field failures, and direction selection are compile- and differential-checked; fieldless `NifMap` decode is verified by local shim integration tests against Rustler 0.37.4 source. |
| `#[derive(NifTuple)]` | Named, tuple, or unit structs map to fixed-arity tuples, with directional selection. Source: `rustler_codegen/src/tuple.rs:8-135`. | **supported.** Fixed arity, field ordering/errors, newtype/tuple/unit shapes, direction selection, and generics are checked. |
| `#[derive(NifRecord)]` | A named, tuple, or unit struct plus required `#[tag = "..."]` maps to `{tag, fields...}`, with directional selection. Source: `rustler_codegen/src/record.rs:9-181`. | **supported.** Tag, arity, field-error, tuple/unit, direction, and generic behavior are checked. Missing or malformed tags receive stable DREAM diagnostics rather than upstream macro panics. |
| `#[derive(NifStruct)]`, `NifException` | A named or unit struct plus required `#[module = "Name"]` maps to an Elixir struct; codegen prefixes `Elixir.`. Exceptions encode `__exception__: true` but decode without requiring the marker. Source: `rustler_codegen/src/ex_struct.rs:9-180` and `rustler_codegen/src/context.rs:221-232`. | **supported.** Module/field checks, extra keys, unit shape, generic/directional behavior, and exception-marker asymmetry are checked. Tuple structs and missing/malformed modules receive stable diagnostics. |
| `#[derive(NifUnitEnum)]` | Unit-only variants map to snake-case atoms; invalid decode raises `invalid_variant`; directional selection applies. Source: `rustler_codegen/src/unit_enum.rs:9-128`. | **supported.** Atom spelling, invalid variants, direction selection, and generics are compile- and differential-checked. |
| `#[derive(NifTaggedEnum)]` | Unit variants map to atoms; tuple variants map to `{tag, fields...}`; named variants map to `{tag, %{field => value, ...}}`; directional selection applies. Source: `rustler_codegen/src/tagged_enum.rs:10-340`. | **supported.** Mixed and empty shapes, exact arity and field errors, extra-key normalization, direction selection, and generics are checked. |
| `#[derive(NifUntaggedEnum)]` | Every variant must be a one-field newtype; decoding tries variants in declaration order and takes the first success. Source: `rustler_codegen/src/untagged_enum.rs:8-99`. | **supported.** Newtype validation, direction selection, generics, failure behavior, and overlapping first-success declaration order are checked. |
| `#[rustler::resource_impl]` | Applies to a concrete `impl Resource`; options are `register = bool` (default true) and `name = "..."`; callback methods synthesize matching `IMPLEMENTS_* = true` constants unless explicitly supplied; registration enters link inventory. Source: `rustler_codegen/src/resource_impl.rs:6-80`. | **supported high-level profile.** Registration, options, callback-presence constants, exact module/native-owner inventory, normal/dirty values/codecs, scheduler-owned destructor/down execution, monitoring, and safe resource binaries are supported. Both registration paths propagate the final constants. Destructor and process-down callbacks register through automatic inventory or the initialization environment. Manual registration outside initialization or duplicate registration returns `ResourceInitError`; resource allocation during load vetoes the transaction. Explicit `false` overrides the method. |
| `rustler::resource!` | Deprecated expression macro locally implements `Resource` and calls init-env registration. Source: `rustler/src/resource/mod.rs:21-39`. | **supported high-level profile.** The macro registers through the same init transaction and its type can use the normal/dirty value, codec, and safe resource-binary paths. Its local default `Resource` implementation declares no callbacks. Raw C resource entry points remain declined. |

## Cargo feature matrix

Upstream features are declared in `rustler/Cargo.toml:51-60`. The shim mirrors
the safe 0.37.4 resolution graph: `default`, `big_integer`, `derive`, `serde`,
and the chained `nif_version_2_14` through `nif_version_2_17` spellings.
External consumer metadata proves their exact unified set. These declarations
are source-compatibility and minimum-capability markers on DREAM, not switches
for a selectable C ABI. The raw-ERTS `allocator` feature remains deliberately
undeclared so requesting it fails during Cargo resolution.

| Feature | Upstream effect | Current state and completion rule |
| --- | --- | --- |
| `default = ["nif_version_2_15"]` | Selects the OTP-22/NIF-2.15 minimum and enables direct term-type inspection. The version chain and minimum ERTS mapping are in `rustler/Cargo.toml:54-59` and `rustler/src/codegen_runtime.rs:144-154`. | **supported as Cargo topology.** DREAM resolves the same default-to-2.15-to-2.14 chain. `TermType` is supported independently; the marker records a compatible minimum rather than selecting an ERTS C ABI. |
| `big_integer` | Enables optional `num-bigint` and exports `types::BigInt` plus the root alias. Source: `rustler/Cargo.toml:53,69-71`, `rustler/src/lib.rs:46-47`. | **supported.** The optional dependency, root/type exports, direct codec, and same-source arithmetic oracle are all enabled only by this feature, exactly as upstream. |
| `serde` | Enables serde plus `rustler::serde` and root `SerdeTerm`. The module exports `atoms`, `from_term`, `to_term`, `Deserializer`, `Serializer`, and its own `Error`. Source: `rustler/Cargo.toml:60,76-78`, `rustler/src/lib.rs:80-84`, and `rustler/src/serde/mod.rs:79-113`. | **supported for high-level normal, dirty, and initialization conversion.** The optional graph, module/root topology, full upstream conversion table, borrowed binary/string lifetimes, detailed errors, and `SerdeTerm` panic contract are implemented. The same-source probe checks stock Rustler against the shim, including an atom-bearing dirty enum and atom-bearing initialization `Result`. |
| `derive` | Empty compatibility feature; proc-macros are re-exported regardless. Source: `rustler/Cargo.toml:55` and `rustler/src/lib.rs:75-78`. | **supported.** The empty spelling resolves, and all derives remain available without it as upstream intends. |
| `nif_version_2_14`, `2_15`, `2_16`, `2_17` | C-ABI capability chain. 2.15 adds term type; 2.16 changes resource registration and adds dynamic resource call; 2.17 raises min ERTS. Sources: `rustler/Cargo.toml:56-59`, `rustler/src/codegen_runtime.rs:144-154`, and `rustler/src/resource/{traits,registration,arc}.rs` feature blocks. | **supported as chained Cargo minimum markers.** DREAM resolves `2_17 -> 2_16 -> 2_15 -> 2_14` exactly. They do not select a C ABI: shipped high-level behavior is available according to this ledger, while raw resource layout selection and dynamic resource calls remain **permanently declined**. |
| `allocator` | Installs `EnifAllocator` globally, forwarding allocations to `enif_alloc`/`enif_free`. Source: `rustler/Cargo.toml:52` and `rustler/src/alloc.rs:1-52`. | **permanently declined and deliberately undeclared.** A request fails Cargo resolution. Use Rust's allocator; DREAM has no ERTS allocator ABI to forward to. |

## Traits, codecs, and ordinary values

Rustler's foundational traits are exactly
`Encoder::encode(&self, Env<'a>) -> Term<'a>` and
`Decoder<'a>::decode(Term<'a>) -> NifResult<Self>`
(`rustler/src/types/mod.rs:47-52`). Its blanket/container implementations are
part of compatibility, not incidental conveniences.

| Upstream family | Upstream source anchor | Current state |
| --- | --- | --- |
| `Term`, `&T`, `Box<T>` | `rustler/src/types/mod.rs:54-87` | The exact traits and value impls are **implemented and focused-tested**. `Box<T>` deliberately retains upstream's implicit `Sized` bound: call through `&dyn Encoder` for a boxed trait object. Generated normal-NIF conversion is checked. |
| `Option<T>` (`nil`) and `Result<T,E>` (`{ok,T}` / `{error,E}`) | `rustler/src/types/mod.rs:89-134` | **supported.** Decoding tries `T` before the absence atom, preserving Rustler behavior when `T` itself accepts `nil`; tagged results are exact and differential-checked. Encoding `None` where the VM's atom table refuses `nil` fails the call as `system_limit` rather than yielding `undefined`, which is `ErlOption`'s distinct absence marker. |
| `HashMap<K,V>` | `rustler/src/types/mod.rs:136-171` | **supported with a source-level caveat.** Encoding and decoding are checked. Two Rust keys that encode to one BEAM term raise `error:nif_panicked`, as stock Rustler unwraps the exact map constructor's error; a map past the VM's container limit, or keys the VM refused to admit (which all encode to the refusal and look like duplicates), fails as `system_limit` instead. If distinct BEAM keys decode to the same custom Rust key, conversion is lossy and the last visited value wins; map visitation order is not portable. |
| Signed/unsigned integers, floats, bool | `rustler/src/types/primitive.rs:4-111`; 128-bit integers in `rustler/src/types/i128.rs:1-131` | The complete value family and generated normal-NIF conversion are **implemented and focused-tested**, including wide-then-cast narrow integers, integer-to-`f64`, and finite-`f32` edges. More stock differential edges remain useful. |
| `String`, `&str` | `rustler/src/types/string.rs:1-45` | Owned and borrowed codecs and generated normal-NIF conversion are **implemented and focused-tested** with UTF-8 binary semantics. |
| `Vec<T>`, slices, `ListIterator`, list term helpers | `rustler/src/types/list.rs:41-215` | **supported.** Value codecs, iterator, empty/prepend/length/cell/reverse helpers, and exact improper-tail behavior are differential-checked. |
| Tuples of arity 0 through 7 and tuple helpers | `rustler/src/types/tuple.rs:9-85` | **supported.** Value codecs plus free get/make helpers are differential-checked. |
| `RangeInclusive<T>` | `rustler/src/types/map.rs:348-370` | **supported.** An absent `step` is accepted, a present one must equal `1`, and descending endpoints are rejected exactly as Rustler 0.37.4. |
| `Path`, `PathBuf`, `&Path` | `rustler/src/types/path.rs:1-29` | **supported.** Borrowed `&Path` decode accepts UTF-8 binary/iodata; owned `PathBuf` decode accepts Rustler's narrower UTF-8 binary/string shape. Encoding is UTF-8-only and returns `nil` for a non-UTF-8 path, matching upstream's asymmetries. |
| `Truthy` | `rustler/src/types/truthy.rs:1-24` | **supported.** Only `false` and `nil` decode false. |
| `ErlOption<T>` | `rustler/src/types/erlang_option.rs:49-175` | **supported.** Standard conversions/traits and `undefined` encoding are present; decoding tries `T` first. |
| `BigInt` | `rustler/src/types/big_int.rs` plus feature export | **Supported** behind `big_integer`: root and `types` aliases, `types::big_int`, the optional dependency, direct value codec, and generated argument/return path are checked. |
| `Error`, `NifResult`, `Return`, `NifReturnable` | `rustler/src/error.rs:9-57`, `rustler/src/return.rs:5-16`, `rustler/src/codegen_runtime.rs:24-142` | **supported for the checked normal and dirty call surface.** Exact `Debug`, aliases, every `Error` variant with `Box<dyn Encoder>`, `Return::{Term,Error}`, owned-binary specialization, Latin-1 atom bounds, live per-VM admission, and the decode/body/encode panic boundary are focused-tested. Dirty outcomes run in the worker arena, borrow the admitted exact VM for atom-dependent encoding, and detach on completion. |

## Admission refusals and output ceilings

Rustler's infallible encoders cannot report a refusal, so DREAM records it against
the call and fails the call, never publishing a placeholder value. These outcomes
are DREAM policy rather than a stock-OTP match: OTP exits the emulator when its
atom table is full and reports an allocation failure for an oversized binary.

| Situation | Outcome |
| --- | --- |
| A new atom the VM's table refuses (returned, raised, `Atom::encode`, or inside a raised `Error::RaiseTerm` payload), on normal and dirty calls | `error:system_limit`. The typed error carries the reason, so it does not depend on `system_limit` being interned in the full table. |
| A string, byte string, or copied resource binary over the 256 MiB NIF binary ceiling | `error:system_limit`. `serde` returns `Error::BinaryRefused` from the serializer, `SerdeTerm::encode` records it, and the call fails the same way, even when a later panic follows the recorded refusal; a copying `ResourceArc::make_binary` returns an empty binary and the call fails. |
| `Env::send` of a message whose encoding was refused, whether the whole message or an element of a tuple, list, or map | Nothing is sent, `send` returns `SendError`, and the call fails as above. Once a call has recorded a refusal, every later `send` in it is refused. |
| A load callback that used a refused value, even if it returns `true` | The load is vetoed (`CoreOnLoadRejection::AdmissionRefused`) and nothing commits. |
| `Term::to_binary` whose ETF would exceed the 256 MiB ceiling | The encoder refuses before it builds the output: each binary (shifted sub binaries included, which are repacked only after the check), string, and big integer is checked against the remaining budget at its exact encoded size before it is copied, and `to_binary` panics, as Rustler's does on a failed serialization. A local BEAM fun, with the values it captures, is encoded under the same ceiling as `term_to_binary/1` encodes it, in normal, dirty, and hot-reloaded NIFs alike. `binary_to_term/1` returns the same fun while the encoding is within that decoder's own limits, 64 MiB by default, so a larger one that `to_binary` accepts does not round-trip. A local fun panics the same way when it is serialized outside a VM with a code server to resolve it, or when the VM has no lambda entry for it. Purged code keeps its lambda entries, and a fun received from another node carries its own metadata, so both still encode. |
| A dirty worker pool that cannot start its threads | `error:system_limit`; no job is recorded, so the same process can call again. Only the call that starts the pool sizes it from the available parallelism. |
| A running dirty pool whose queued jobs plus outstanding reservations reach 65,536 | `error:system_limit`; the call is refused before its arguments are detached and no entry is recorded, so the same process can call again once the queue drains. Each pool (CPU and I/O) is bounded separately; running jobs are bounded by the worker count. A call reserves its place before detaching and gives it back if its arguments cannot be detached, so a malformed call against a warm pool briefly holds a reservation without ever enqueueing a job. A call that finds the pool cold detaches first and reserves after the pool starts, so a racing first call can be refused after detaching. |
| A dirty call whose argument cannot be detached for a worker | `badarg`, completed on the calling thread without taking a worker turn or a queue slot, and without starting a pool that is not yet running. |

## Handle types and helpers

| Type or helper group | Upstream source anchor | Current state |
| --- | --- | --- |
| `Atom` methods/traits and built-in accessors | `rustler/src/types/atom.rs:10-152,244-288` | **supported except the named representation/raw boundaries.** Root codec use, standard equality/hash, one-way `Atom == Term`, `Send + Sync`, `atoms!`, `to_term`, `from_term`, Latin-1 constructors/lookups, `Term::atom_to_string`, exact built-in accessors, and `is_truthy` are checked. Only the `false` and `nil` atoms are falsey; an empty list is truthy. `Copy` is permanently incompatible with DREAM's owned canonical `Arc<str>` identity; the shim is loudly `Clone`. Raw `as_c_arg` is declined. DREAM's canonical atom identity and text access stay behind the adapter: the env-free macro helper lives only in the doc-hidden generated ABI, while compile-fail evidence rejects the non-upstream `Atom::{from_name,as_str}` spellings and the shim no longer implements equality against DREAM's raw term type. |
| `LocalPid` methods/traits and `Env::{pid,is_process_alive,whereis_pid}` | `rustler/src/types/local_pid.rs:8-89`, `rustler/src/env.rs:134-164` | **supported for normal, admitted dirty, and initialization calls.** Generated codec echo, local-only decode (remote pid is `BadArg`), caller pid, observed liveness, equality, hash, OTP's serial-then-number within-VM ordering, and process-name lookup are checked. `whereis_pid` preserves Rustler's direct/dead/name/port and remote-pid-panic edges. Initialization is bound to the real `load_nif/2` caller; dirty reads route through scheduler ownership and do not grant effects. A lightweight opaque domain retained beside the pid makes colliding values from independent in-process VMs unequal and rejects foreign liveness, encoding, and send without retaining VM registries. Upstream `Copy` is permanently incompatible with DREAM's owned identities; the shim is loudly `Clone`. Raw C conversions are declined. |
| `Reference<'a>` methods/traits and `Env::make_ref` | `rustler/src/types/reference.rs:9-63` | **supported for ordinary, dirty, and initialization calls.** The shim has Rustler 0.37.4's environment-scoped `Copy` term-wrapper shape, `Deref<Term>`, `From`/`TryFrom`, codecs, lifetime-generic checked same-arena `in_env`, and VM-owned creation. Ordinary calls mint through live `EnvOps`; initialization receives a narrow object-safe mint; dirty calls borrow the exact VM's mint for one worker arena. All use the VM's canonical local node and counter shared by DREAM reference sources. A mismatched callback arena panics; independently owned environments are classified with the permanently declined `OwnedEnv` family. |
| `Term<'a>` core, inspection, list/map/tuple/binary extensions | `rustler/src/term.rs:15-167`, `rustler/src/dynamic.rs:47-118`, and `rustler/src/types/{atom,binary,list,map,tuple}.rs` | **supported for safe normal and dirty calls.** Both use a call arena; dirty argv/results cross the thread boundary only as detached owners. `Term::decode`, lifetime-generic checked same-arena `in_env`, inspection, list/map/tuple/binary/iodata helpers, `to_binary`, `hash_internal`, `hash_phash2`, and safe standard traits are covered. `Hash` writes `hash_internal(0)` as upstream does. Internal values are VM-local; `phash2` is portable. Raw `new`/`as_c_arg` and distinct-owner movement remain absent or declined. Raw `get_erl_type` is permanently declined with a compile-time migration to `get_type`, because its return type belongs to `sys`. DREAM uses an exact ordering tie-breaker to preserve Rust's `Eq`/`Ord` law. |
| `TermType` / `dynamic::get_type` / `Term::is_*` | `rustler/src/dynamic.rs:9-118` | **supported.** All upstream variants and predicates are checked, including the default-feature partial-bitstring distinction. |
| `Binary<'a>` | `rustler/src/types/binary.rs:269-482` | **supported for the safe normal/dirty call surface.** Direct input aliases arena-rooted bytes; Rustler 0.37.4 changed iodata inspection to root and re-encode the flattened binary and added `From<Binary> for Term`, both of which the oracle checks. Conversions, `to_term`, equality/hash/borrow traits, and term helpers are covered. Checked subbinary preserves overflow/bounds errors and the rooted view, and checks its range against the binary's own bytes before any parent view is pinned, on normal and dirty calls: up to 64 bytes copy into small storage, while larger and nested views retain their root allocation exactly as observed through `binary:referenced_byte_size/1`. The stock/shim threshold probe covers `0/1/64/65/128`, nesting, an unaligned whole-byte input, patterned value bytes, and `binary:copy/1`. Unsafe unchecked subbinary remains absent under DREAM's safe-Rust policy. |
| `OwnedBinary` | `rustler/src/types/binary.rs:107-267` | **supported for the exact safe surface.** Allocation/mutation/resize, conversion, release, borrow/deref, equality/hash, and collection are implemented. Upstream leaves new bytes unspecified while DREAM zero-fills, so callers must write before relying on content. Collecting an iterator reserves the greater of its lower bound and its upper bound capped at 1 MiB (Rustler reserves the whole upper bound), so a loose upper bound cannot make the reservation itself refuse a collection whose actual length is within the 256 MiB ceiling; the operating system can still refuse an allocation. Growth is capped at the ceiling and a byte past it panics. Raw `from_raw` is declined. Compile-fail evidence also rejects DREAM-only `from_vec`/`from_slice` conveniences; portable code allocates with `new` and writes through `as_mut_slice`, or collects an iterator. |
| `NewBinary<'a>` | `rustler/src/types/binary.rs:478-532` | **supported for normal and dirty calls.** A call-branded owned buffer exposes immutable/mutable slices and deref, then consuming conversion freezes and roots `Binary` or `Term`. It is not a codec, resizable, or independently owned. DREAM zero-initializes and currently copies completed nonempty bytes at freeze time; callers must initialize bytes and cannot rely on storage placement. |
| Map construction/mutation and `MapIterator` | `rustler/src/types/map.rs:9-370`, `rustler/src/types/mod.rs:136-185` | **supported for the checked normal/dirty call surface.** Empty/from-array/from-pair construction, exact duplicate-key rejection, get/size/put/remove/update, `HashMap`, Range decode, and double-ended map iteration are checked, including dirty atom-key admission through the dirty call's exact-VM handoff. Iterator results are normalized because OTP does not define a portable pair order. |
| Tuple and Elixir-struct free helpers | `rustler/src/types/tuple.rs:9-24`, `rustler/src/types/elixir_struct.rs:14-25` | **supported within one callback environment.** Tuple get/make and exact `make_ex_struct` / `get_ex_struct_name` behavior are compile- and stock/shim checked, including Latin-1 module atoms and `BadArg` for wrong shapes or markers. The supported source path has only call-scoped terms from the destination arena. Rustler can obtain an independently owned source through `OwnedEnv`; that owner and its distinct-environment tuple-copy shape are permanently declined. |
| Iodata (`Term::decode_as_binary`, `Binary::from_iolist`) | `rustler/src/term.rs:82-101`, `rustler/src/types/binary.rs:348-370` | **supported.** DREAM uses its OTP-pinned iodata substrate. On iodata, both Rustler 0.37.4 paths root and re-encode the flattened binary; direct binary input naturally remains that binary. The oracle checks the two flattened `abcde` results independently. |

## Environment, scheduling, resources, and declined raw APIs

| Surface | Upstream source anchor | Current state |
| --- | --- | --- |
| `Env::{error_tuple, send, whereis_pid, binary_to_term, binary_to_term_trusted}` and `env::SendError` | `rustler/src/env.rs:29-202` | **supported for the checked high-level profile.** `error_tuple`, `whereis_pid`, and local-pid `send` are supported for normal, admitted dirty, and initialization calls. Dirty query and send authority are structurally separate; dirty `send` detaches its encoded term and synchronously routes by caller home to the exact prepare/trace/commit executor used by normal calls. Initialization calls the same executor through its real load caller. These paths report dead/exiting admission through exact `SendError`, wake resident or sibling targets, preserve ordinary process trace-before-payload ordering, and use Rustler's null-message-env undefined token with no sequence SEND. Foreign-VM pids and missing effect authority reject before invoking the message encoder. Live/self/dead behavior is in the same-source oracle; caller/target exit races, token, trace, cross-home routing, shutdown, and cross-VM cases are focused-tested. The safe and unsafe ETF method signatures are supported for portable ETF in ordinary, initialization, dirty, destructor, and down-callback Envs: exact first-prefix use, trailing input, safe/trusted atom admission, nested compressed rejection, and the per-VM active/staged export-entry lifecycle (including import, `on_load`, delete, purge, and non-callable stubs) are checked. Uncompressed same-VM `LOCAL_EXT` and live magic-resource recovery are supported. Direct ETF, textual `ref_to_list`/`list_to_ref`, and generic distribution re-encoding use the same weak association; expired, foreign, stale-incarnation, and terminal identities do not recover. Raw `as_c_arg`/unsafe constructors are declined. |
| `schedule::{SchedulerFlags, consume_timeslice}` | `rustler/src/schedule.rs:5-14`; OTP behavior is separately verified in the scope/tests | **Supported.** `SchedulerFlags` has exact root/module topology and values `0/1/2`. `consume_timeslice` has checked normal 100% and dirty 100% observations, first-`Env` arity; broader cumulative sequences remain an oracle extension rather than a missing API. Unmodified dirty bodies deliberately remain run-to-completion. |
| `OwnedEnv`, `SavedTerm` | `rustler/src/env.rs:204-350` | **permanently declined.** Use explicit VM/process handles and canonical `OwnedTerm`; no handleless process-global VM is introduced. |
| `thread::{spawn, JobSpawner, ThreadSpawner}` | `rustler/src/thread.rs:7-64` | **permanently declined.** `spawn(env, body)` first captures the call-scoped caller PID, but the spawned worker then creates a handleless `OwnedEnv` and uses arbitrary-thread `send_and_clear`; `JobSpawner` exists to choose that worker. Port work to explicit host/runtime ownership. |
| `thread::is_scheduler_thread` | `rustler/src/thread.rs:66-70`; it returns `enif_thread_type() > 0`, whose normal/dirty values are in `rustler/src/sys/types.rs:299-302` | **supported.** A Rustler-only nested dispatch guard reports true in normal NIF bodies, DirtyCpu/DirtyIo worker bodies, module-load callbacks, resource destructors, and resource `down` callbacks; unmanaged host threads and direct off-slot shim calls report false. The guard is unwind-safe and `!Send`; it is not a scheduler hot-loop flag and grants no VM capability. The stock/shim same-source oracle covers every claimed context. |
| `Resource` callbacks/constants | `rustler/src/resource/traits.rs:36-64` | **supported high-level profile.** Callback-presence constants are honored. Custom destructors, process-down callbacks, and ordinary final `Drop` run through bounded scheduler-owned work with fresh no-caller environments. Raw 2.16 `dyncall` is permanently declined. |
| `ResourceArc` identity, codec, binary, monitor/demonitor | `rustler/src/resource/arc.rs:25-260`; OTP `erts/emulator/beam/erl_nif.c::{enif_alloc_resource,enif_make_resource_binary,enif_get_resource}` | **supported high-level profile.** Immutable shared identity, exact normal/dirty VM/generation/type leases, owned and borrowed codecs, stable reference behavior, mixed ownership, wrong-type/two-VM rejection, old-generation retention, dirty run-to-completion, scheduler-owned destruction, independent process monitors, and safe resource-owned binaries (`ResourceArc::make_binary` enforces `for<'a> FnOnce(&'a T) -> &'a [u8]`, rejecting closures that capture non-resource local slices) are supported. Small copied binary views and materialized resource-backed binary bytes deliberately lose resource identity. Encoding a resource term publishes only a weak same-VM reference association: direct ETF, `LOCAL_EXT`, and textual references recover the exact allocation while it remains live on the same VM, but bytes and text never retain or resurrect it. ERTS defines no supported load/upgrade allocation behavior; DREAM vetoes `ResourceArc::new` inside a `load` callback. |
| `Monitor`, registration, `#[resource_impl]`, `resource!` | `rustler/src/resource/monitor.rs:3-30`, `rustler/src/resource/registration.rs:16-243`, `rustler/src/resource/mod.rs:15-39`, and `rustler_codegen/src/resource_impl.rs:6-84` | **supported Rust source surface.** Transactional registration propagates destructor/down callback metadata. `Monitor` matches Rustler's opaque, `Copy`, `Clone`, `PartialEq` surface and dropping it is inert. Its operational identity remains exact across resources and VMs while the registry uses DREAM's canonical `VmIdentityDomain`. Monitoring, independent demonitoring, target-exit callback delivery, destruction cancellation, and exact callback context are operational. A drain report's `down_callbacks_skipped` counts dequeued `down` callbacks whose payload is gone or no longer reborrows as its type; they are neither run nor panicked. Resource types are named within their module, as OTP keys them by module and name: a module's reload retires only that module's types. Each Rust type a load opens is committed, even when two share a name, as OTP commits every created type and stock Rustler keeps a handle per Rust `TypeId`; only a second opening of the same Rust type within one load replaces its earlier one. Each module keeps its own registration of a Rust type it shares with another module, so one module's load or reload never retires the other's handles. An allocation names only its Rust type, so a shared type allocates under the module that committed it last. Raw C constructors/arguments/open-resource calls are declined. |
| `sys`, `wrapper`, C-facing `codegen_runtime`, `Term::get_erl_type`, `dynamic_resource_call` | `rustler/src/{sys.rs,wrapper.rs,codegen_runtime.rs}`, `rustler/src/term.rs:142-148`, and `rustler/src/resource/arc.rs:174-196` | **permanently declined.** `get_erl_type` returns raw `sys::ErlNifTermType`; use safe `Term::get_type` / `TermType`, with a compile-fail proof preserving that migration. Use the high-level shim or port to DREAM-native APIs for the rest. No public `NIF_TERM`, `NIF_ENV`, `ErlNif*`, `enif_*`, dynamic `.so`, or C resource-call compatibility is planned. |

## Current proof boundary

The support labels above are bounded by concrete checks rather than inferred
from similarly shaped DREAM types:

| Evidence | What it proves | What it does not prove |
| --- | --- | --- |
| `acceptance/rustler_oracle/` (`native/rustler/src/lib.rs` plus `lib/ported_nif.ex`), retained by `cargo xtask check-rustler-oracle` | Same-source stock/shim certification covers application codecs, all eight derives, return/error semantics, ordinary codec families, exact map helpers and duplicate rejection, double-ended `MapIterator` cursor laws, list/tuple/binary/iodata helpers, `NewBinary`, inspection, panics, scheduling, direct terms, and normal-call resource construction/owned+borrowed decode/mutation/identity/wrong-type/cross-process ownership. Its dirty probes cover `Term`, `Binary`, `Reference`, `LocalPid`, caller/liveness/name queries, self/sibling/dead local-pid send, `ResourceArc` construction/owned+borrowed decode/return, a borrowed application decoder, recursive atoms, atom-independent and atom-bearing Serde, all five `Error` variants, fresh references, safe/trusted ETF, and panic recovery. The dirty NIF return-value probe (`dirty_vm_values`) runs through direct MFA, a captured external fun, `apply/2`, and `apply/3`; a nested `maps:update_with/3` call uses `&Native.dirty_vm_error/1` to prove that an atom-returning DirtyIo callback retains the exact-VM handoff through the higher-order continuation. The first Native call is a dynamic resource constructor, pinning wrapper autoload, `on_load`, retry, and capability installation before any direct native dispatch. Stock-Rustler/DREAM-shim-only legs additionally compare load-callback references, caller codec/liveness, direct and registered-name lookup, atom create/existing lookup, `error_tuple`, self-send, atom-bearing Serde, direct repeated load/applied-load rejection, the broader high-level Serde table, unchanged `rustler_logger` delivery, a scheduler-owned custom destructor's reference/ETF/process-query/send capabilities, safe resource binaries across tested windows, copied/retained thresholds, send, dirty calls, panic, materialization, final ownership, and generation replacement, same-source `LOCAL_EXT` and weak resource-reference recovery in ordinary, dirty, destructor, and process-down contexts, plus one realistic stateful resource that composes mutation, retained-binary decoding, monitor/down, demonitor, and final destruction. | Cross-environment terms, raw APIs, and post-VM-teardown behavior. Focused DREAM tests own exact-VM, foreign, expired, stale-incarnation, terminal, and generic-distribution cases that stock Rustler's one-VM process cannot always express. ERTS's undefined, assertion-protected initialization allocation is source-verified and DREAM's load-callback veto is locally tested instead of executed as a stock oracle. |
| `crates/dreamvm-cli/tests/dream_local_ext_diff.rs` | One unchanged BEAM probe creates separate runtime-local encodings on pinned OTP and DREAM, then compares their semantics: nested internal pid/port/reference round-trip, compressed local round-trip, corrupt wrapper-hash rejection, and both `local`/`deterministic` conflict orders. It deliberately never compares the opaque runtime-local bytes. | Foreign/two-VM, restart, stale-incarnation, and terminal-runtime rejection. Those require capabilities a stock one-VM escript cannot express and remain covered by focused DREAM ETF tests. |
| `tests/external-consumers/rustler-feature-*` and `rustler-allocator-declined` under `cargo xtask check-sdk-consumer` plus the conditional BigInt UI contract | Default and explicit consumers unify the exact safe 0.37.4 feature set and NIF-version chain; root and `types` BigInt paths are absent by default and present with `big_integer`; the serde module/root paths are present only in the explicit consumer; the resolved shim version is exact; Cargo resolution rejects the absent ERTS-backed `allocator` feature. | Runtime conversion behavior or a selectable C ABI. |
| `crates/dreamvm-rustler-shim/tests/{nif_ui,init_ui,call_arena_ui,resource_ui,surface_ui}.rs` | External-facade compile behavior for macro grammar, semantic normal/dirty conversion including borrowed application codecs, resources, safe `make_binary`, monitor/demonitor methods, and serde, lifetime/thread/cross-call exclusion, malformed options, and loud init rejection. Negative surface cases keep `OwnedEnv`/`SavedTerm`, worker spawners, raw C modules, `EnifAllocator`/`Nif`, NIF-2.16 dynamic resource calls, `make_binary_unsafe`, DREAM-only Atom/OwnedBinary conveniences, DREAM's dirty-capability constructors and binders, and unrelated implementation types unreachable. The `make_binary` selector rejects an unrelated captured slice at compile time. | Runtime load/destructor/monitor lifecycle and unshipped generated/feature families. |
| `crates/dreamvm-rustler-shim/tests/smoke.rs`, shim unit tests, and scheduler query/effect tests | Generated module/name/arity/cost metadata, Env-pole selection and root promotion, exact normal semantic outcomes and Latin-1 limits, dirty worker rehydration for terms/borrows/references/fallibility/panic/resources, exact-VM atom/reference/ETF admission, exact old/current resource generations, wrong-type/two-VM resource rejection, magic-reference identity/final Drop, admitted query-only authority, separately admitted send authority, two-scheduler caller/domain/liveness/name/send routing, process-bound initialization atoms/pids/liveness/name/send/Serde, exiting-caller rejection with body completion, pre-encode unsupported off-slot and foreign-domain rejection, wake/closure behavior, run-to-completion, saturation, and helper units. Shared executor tests cover target exit races, waiting wakeup, trace-before-payload ordering, and undefined/no sequence-token propagation. | Stock compatibility unless the same case also appears in the ETF oracle. |

## `OwnedEnv` and arbitrary-thread send

State: **permanently declined** for the exact Rustler API and ownership
semantics.

Rustler's `OwnedEnv` (`rustler/src/env.rs:204-350`) is a process-independent
term workspace:
`OwnedEnv::new().run(|env| ...)` builds terms outside any call,
`send_and_clear(pid, f)` sends from a non-VM thread (and *panics* on a
VM-managed thread), and `save`/`SavedTerm` moves a term across `run` calls and
threads with generation checks. The dominant real-world use is a worker thread
streaming progress messages back to a BEAM process.

This process-independent environment and arbitrary-thread send assumption is a
semantic boundary DREAM does not reproduce. Rustler assumes one global VM per
OS process; a bare `OwnedEnv::new()` carries no VM handle. DREAM supports
multiple `Vm`s per process and requires explicit ownership, so introducing
process-global "the VM" state is declined rather than retained as an
implementation design gate.
Rustler worker-thread APIs coupled to that handleless send model are declined
with it. In particular, `thread::spawn(env, body)` first captures the caller
PID from its call-scoped `Env`, but the selected `JobSpawner` then runs a worker
that creates `OwnedEnv::new()` and calls `send_and_clear`
(`rustler/src/thread.rs:28-64`). That worker step, not caller-PID capture, is
the permanent boundary.

The independent `thread::is_scheduler_thread()` query is not part of this
decline. It reports true only around Rustler-compatible normal, dirty-worker,
and module-load callback dispatch, and false for unmanaged/direct off-slot
calls (`rustler/src/thread.rs:66-70`). This narrow dispatch marker also
classifies resource destructors and resource `down` callbacks as scheduler
work.

The migration is a source change with explicit ownership: host-side sends go
through `Node` / `ProcessHandle`, and values retained across contexts use
canonical `OwnedTerm` and explicit destination recipes. Exact `SavedTerm`
APIs tied to `OwnedEnv` are declined;
detached terms and explicit-handle off-thread work are not. The compatibility
facade compile tests pin rejection; explicit-handle APIs provide the migration.

## The C `erl_nif` ABI

State: **permanently declined** (permanently out of scope).

DREAM loads no shared objects. The shim's entire premise is the opposite
mechanism: the NIF functions are compiled into the executable, and the
module-keyed interception answers `load_nif` precisely *because* there is no
`.so` and nothing to version-range against an external ABI. Binary `erl_nif`
compatibility would require an Eterm-emulation arena and roughly 90 `enif_*`
shims coupled to term-representation internals, serving a population that
re-authoring and this Rustler source shim already address at the source level.
A Rustler crate by definition has Rust source, so compiling against the source
shim avoids any C ABI layer.
