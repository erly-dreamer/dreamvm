<!-- Maintainer-only internal record. Not part of the public learning path. -->

# Rustler shim compatibility surface ledger

Maintainer-only internal record. Not part of the public learning path.

This maintainer document maps the Rustler compatibility surface against what
the `rustler`-named source shim actually delivers. It is the authoritative
completion ledger and design sequence for the high-level Rustler 0.37.4 surface;
the [crate scope](../crates/dreamvm-rustler-shim.md) remains the authority on
what exists today. Public guidance must summarize current supported behavior
without importing this audit history or advertising a design-gated row.
The current runtime executes the unchanged ported-NIF Rust source and Elixir
wrapper against the same stock Rustler 0.37.4 oracle. Its value and codec,
resource-lifecycle, and custom-tracer expressions agree in full stdout with
the assembled DREAM executable. The example uses pinned host Mix for BEAM
compilation; the resulting modules and linked callbacks execute on DREAM.
The [public workflow](../reference/rust-sdk/native-functions.md#current-examples-and-evidence)
keeps that compile-time and runtime distinction explicit.

The external linked-Rustler consumer additionally qualifies actual module
activation, current external versus retained local generations, independent
VMs, resource monitors and final-owner cancellation. Its held resource-bearing
dirty body runs once through caller death, discards the dead caller's result,
and keeps the old-generation resource binary alive until its final owner
retires. Load-callback veto and panic preserve already-performed sends while
rolling back unpublished registration, leave the committed BEAM fallback
usable, and permit a successful retry. Owning initialization and terminal
controls cover refusal, cancellation and exact-VM capabilities. These are
supported-profile contracts, not a promise of the raw C NIF ABI or a newer
Rustler source version. Fresh ordinary assembly and integrated release checks
remain required when accepting a changed runtime.

The [source-version policy](../crates/dreamvm-rustler-shim.md#supported-source-version)
retains 0.37.4. Common-source stock controls on 0.38 do not qualify its new
APIs; a future upgrade must update the package, feature graph, generated entry,
ledger, public guidance and corpus anchor through one qualified consumer.

Rustler 0.37.4's `Env` has no owned BEAM-call selection API. DREAM-native
process-aware callbacks expose `ProcessBifContext::apply` and `apply_fun`
through their separate public contract. This ledger does not promise that
those methods are available on a Rustler `Env`, and their presence does not
qualify a Rustler lifecycle or generation row.

Authorities: the shim's scope doc
(`docs/crates/dreamvm-rustler-shim.md`), the BIF-authoring decision
(`docs/design/native/bif-authoring-ergonomics.md`, 2026-07-18) that made Rustler
compatibility a prioritized on-ramp,
and ADR 0025, which fixed the Rust-native boundary as the spine and put the C
`erl_nif` ABI permanently out of scope. ADR 0025's original point 6 ("rustler
compatibility is a migration guide, not an API shim") was revisited by the
2026-07-18 decision on adoption grounds; the shim is that revisit. Completion
now includes resources and the rest of the high-level surface up to the
permanent `OwnedEnv` and raw-C boundaries below.

## Audit authority and status language

The stock oracle's committed lock file
(`examples/ported-nif/native/rustler/Cargo.lock`) selects these exact crates.io
artifacts:

- `rustler` 0.37.4, checksum
  `875c8fe88089b9bbc0977385e107d35bfae740c6b0734e60a1e9cc82d0017f49`;
- `rustler_codegen` 0.37.4, checksum
  `afb5848e9c4cf3796f190d9b4516523af27f3444a3af1771f20465f6586d40b2`.

The first unchanged dependency proof adds these exact published packages:

- `rustler_logger` 0.4.3, checksum
  `d67518b1450dfb3e6654c6e5067cf97d2644d0cbee5ad0758f598a9ab7c19aca`;
- `rustler_logger_macro` 0.4.3, checksum
  `18b1ded502129491e7eb96ad79a4600b3bf325442ec880aec204e8e31910c01d`;
- `scoped_thread_local` 1.0.0, checksum
  `72f74536a5851ef52e5e8a5e8ba1449fe69a310181df41c453a0b31d0d9a3a0c`;
  and
- `proc_macro_tools` 0.1.17, checksum
  `73896fc97fb55b1845bcc4517428528b08970fd3042262cf0f5207763e2bacef`.

Their remaining transitive selections are recorded in the same committed lock
file; this list names the dependency proof's direct and macro-layer anchors
rather than duplicating the whole Cargo graph.

Both packages now come from the same 0.37.4 release. References such as
`rustler/src/env.rs:29-350` and
`rustler_codegen/src/nif.rs:11-156` below name files and line spans in those
exact registry sources. They are the source anchors for upstream contracts.
The workspace `Cargo.lock` instead selects DREAM's local package named
`rustler`, so it is not evidence about upstream topology.

The completed
[performance-isolation audit](../perf/experiments/rustler-performance-isolation.md)
uses these same source locks for normal/dirty dispatch, conversion ordering,
and timeslice accounting. It found no adapter work on pure-BEAM or ordinary
DREAM-native paths, no scheduler wait on a dirty body, and no application
callback under the compatibility runtime locks audited there. Its comparison
is a path-and-ownership result backed by existing component instruments, not a
universal Rustler/native latency ratio.

The completed security-surface audit uses the same exact-owner boundary for
static normal, dirty, and process-aware registrations. Local wrapper
interception, shared MFA dispatch, and synchronous external-fun re-entry all
reject before decoding or entering an unactivated body. Activation and
resource authority belong to the declaring crate's module generation in one
code server. Local interception retains exact current-or-old authority, while
fully-qualified MFAs and named external funs select committed current code. A
single owned registry snapshot decides admission and supplies the resource
capability, so reload cannot mix generations between those stages. A vetoed or
replacement generation and a same-named module in another in-process VM cannot
borrow an active thread-local generation. The facade audit and compile-fail
corpus keep raw C modules, dynamic resource calls, handleless environments,
worker spawners, and private runtime crates outside supported application
source. These are correctness and accidental-authority boundaries for trusted
in-process Rust, not a sandbox claim.

The audit uses three status terms:

- **supported**: the upstream source shape compiles unchanged and the
  stock-BEAM/shimmed-DREAM oracle checks the observable behavior;
- **partial / design-gated**: some spelling or behavior may work, but the
  complete upstream contract is not implemented or not yet differentially
  proven; and
- **permanently declined**: DREAM will not implement that semantic model.
  Completion requires a deliberate compile-time rejection and a documented
  source migration, not an accidental missing item.

"Landed" is not a fourth state. A method-level proof does not make its whole
type, module, trait family, or Cargo feature supported. Design-gated rows must
eventually become supported or permanently declined; the gate is only a
current implementation status. The completed ledger contains no
`partial / design-gated` row.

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
ABI; only a DREAM-created dispatch call supplies real runtime authority. The
`NifExternalTermDecoder`,
`NifReferenceMint`, and `NifLoadProcessEnv` trait names are likewise reachable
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
| `rustler::{Decoder, Encoder}` | **supported for implemented codec families and application impls** | The exact root traits run normal and dirty NIF argument/return conversion over one call arena and are also available inside the module-load callback's private arena. Dirty codecs stay within the arena; atom-dependent codecs use D2-VM, process codecs use D2-process, and `ResourceArc` uses D2-resource. Initialization uses the bounded real-caller/VM capability for atom and local-pid codecs. Ordinary Rustler-local codecs and all eight generated derives are present; feature modules remain. Upstream: `rustler/src/types/mod.rs:47-185`. |
| `rustler::{ErlOption, ListIterator}` | **supported** | Root aliases, codecs, standard conversions/traits, and exact list iteration behavior are present and differential-checked. Upstream: `rustler/src/types/{erlang_option,list}.rs`. |
| `rustler::NewBinary` | **supported for normal and dirty calls** | The root alias and `types::binary::NewBinary` path provide the upstream mutable slice, deref, and consuming `Binary`/`Term` conversions. The three-leg oracle covers mutation and zero length. DREAM zero-initializes and currently copies completed nonempty bytes at freeze time; neither behavior is a portable Rustler promise. Upstream: `rustler/src/types/binary.rs:478-532`. |
| `rustler::MapIterator` | **supported for normal and dirty calls** | The root alias and `types::map::MapIterator` path provide Rustler 0.37.4's constructor, decoder, forward iterator, and double-ended cursor laws. DREAM eagerly snapshots O(map size) pairs. OTP leaves pair order unspecified, so the oracle checks content and within-instance forward/reverse behavior without comparing raw stock/DREAM order. Upstream: `rustler/src/types/map.rs:281-345`. |
| `rustler::{Monitor, Resource, ResourceArc, ResourceInitError}` | **supported high-level profile** | Normal/dirty `ResourceArc` construction, `From`/`Clone`/`Deref`, stable reference encoding, owned and borrowed decoding, `Term::try_get_resource`, and safe `make_binary` are supported with exact VM/generation/type leases. Retained resource binaries decode like opaque resource references; copied small views, `binary:copy`, and ETF materialization lose that identity. Dirty transport retains the exact generation and owner through completion. `Resource` registration propagates callback-presence constants. Custom destructors, process-down callbacks, and ordinary Drop run as bounded scheduler work with exact-generation callback authority. `ResourceArc::monitor/demonitor` and the matching Env methods use operational, copyable, exact-VM `Monitor` tokens. ERTS has a checked-build assertion and no defined supported allocation behavior in load/upgrade contexts; DREAM vetoes allocation from its load callback rather than queueing this as compatibility work. Unchecked and raw C helpers remain declined. Upstream: `rustler/src/lib.rs:49-50`, `rustler/src/resource/monitor.rs:3-30`, `rustler/src/resource/traits.rs:24-63`, `rustler/src/resource/arc.rs:16-260`, and `rustler/src/resource/error.rs:1-8`; OTP: `erts/emulator/beam/erl_nif.c::{enif_alloc_resource,enif_make_resource_binary,enif_get_resource}`. |
| `rustler::{SchedulerFlags, Error, Return, NifResult}` | **supported for the checked normal and dirty call surface** | `SchedulerFlags` is present at the root and through `schedule` with exact values `Normal = 0`, `DirtyCpu = 1`, and `DirtyIo = 2`. `Error`, `Return<'a>`, and `NifResult` have exact checked normal and dirty outcomes, including all five `Error` variants and atom-bearing payloads through the dirty exact-VM capability. Sources: `rustler/src/{schedule,error,return}.rs`. |
| `rustler::{OwnedEnv, spawn, JobSpawner, ThreadSpawner}` | **permanently declined** | These names implement the handleless process-independent environment and arbitrary-thread send model. Migrate to explicit `Vm`/`Node`/`ProcessHandle` ownership and canonical `OwnedTerm` values. Upstream: `rustler/src/env.rs:204-350` and `rustler/src/thread.rs:7-70`. |
| `rustler::{EnifAllocator, Nif}` | **permanently declined** as direct API | Both are C-entry/ERTS infrastructure rather than the high-level source model. Use Rust's allocator and `#[nif]`/`init!`; do not construct raw NIF entries. Upstream: `rustler/src/alloc.rs:1-52` and `rustler/src/nif.rs:1-27`. |
| `rustler::types` | **supported for the itemized safe high-level profile** | Safe aliases for `Atom`, `Binary`, `Decoder`, `Encoder`, `ErlOption`, `ListIterator`, `LocalPid`, `MapIterator`, `NewBinary`, `OwnedBinary`, and `Reference` are present; feature-enabled builds add `BigInt`. The shipped codec paths include `atom`, `big_int`, `binary`, `elixir_struct`, `erlang_option`, `i128`, `list`, `local_pid`, `map`, `path`, `primitive`, `reference`, `string`, `truthy`, and `tuple`. Feature, resource, distinct-owner environment, and deliberately declined raw paths remain separately classified. Upstream: `rustler/src/types/mod.rs:4-52`. |
| `rustler::dynamic` and ordinary safe module paths | **supported for shipped items** | Inspection and ordinary type paths are present. `env::Env`, `error::Error`, and `return::Return` now match the upstream aliases, while the unshipped `Env` verbs and associated types remain gated by their behavioral rows. Sources: `rustler/src/lib.rs:52-67` and `rustler/src/types/*`. |
| `rustler::schedule` | **supported** | `SchedulerFlags` has exact upstream discriminants through both the module and root alias; `consume_timeslice` has the checked behavior described below. Upstream: `rustler/src/schedule.rs:5-14`. |
| `rustler::thread` | **supported query with a permanently declined worker family** | `is_scheduler_thread` is present and checked true in normal, DirtyCpu, DirtyIo, and module-load callback contexts and false on unmanaged/direct off-slot calls. `spawn`, `JobSpawner`, and `ThreadSpawner` remain permanently declined with the handleless worker-send model. Upstream: `rustler/src/thread.rs:7-70`. |
| `rustler::serde` and root `SerdeTerm` | **supported for normal, dirty, and initialization Envs** | The feature-gated module exports `atoms`, `from_term`, `to_term`, `Deserializer`, `Serializer`, and its exact `Error`; root `SerdeTerm<T>` preserves upstream's transparent codec and panic behavior. The stock/shim probe covers borrowed text, structs, all enum variant shapes, maps, options, sequences, non-finite-float rejection, atom-independent and atom-bearing dirty values, and an atom-bearing initialization `Result` round trip. Upstream: `rustler/src/lib.rs:80-84` and `rustler/src/serde/{mod,de,ser,error,atoms,util}.rs`. |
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
| `#[derive(NifMap)]` | Named or unit struct fields map to atom keys; `#[rustler(encode)]`/`decode` may select one direction. Source: `rustler_codegen/src/map.rs:8-128` and `rustler_codegen/src/context.rs:25-38`. | **supported.** Generic/lifetime bounds, raw identifiers, extra-key normalization, field failures, direction selection, and unit shape are compile- and differential-checked. |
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
| `Option<T>` (`nil`) and `Result<T,E>` (`{ok,T}` / `{error,E}`) | `rustler/src/types/mod.rs:89-134` | **supported.** Decoding tries `T` before the absence atom, preserving Rustler behavior when `T` itself accepts `nil`; tagged results are exact and differential-checked. |
| `HashMap<K,V>` | `rustler/src/types/mod.rs:136-171` | **supported with a source-level caveat.** Encoding and decoding are checked. If distinct BEAM keys decode to the same custom Rust key, conversion is lossy and the last visited value wins; map visitation order is not portable. |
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

## Handle types and helpers

| Type or helper group | Upstream source anchor | Current state |
| --- | --- | --- |
| `Atom` methods/traits and built-in accessors | `rustler/src/types/atom.rs:10-152,244-288` | **supported except the named representation/raw boundaries.** Root codec use, standard equality/hash, one-way `Atom == Term`, `Send + Sync`, `atoms!`, `to_term`, `from_term`, Latin-1 constructors/lookups, `Term::atom_to_string`, exact built-in accessors, and `is_truthy` are checked. Only the `false` and `nil` atoms are falsey; an empty list is truthy. `Copy` is permanently incompatible with DREAM's owned canonical `Arc<str>` identity; the shim is loudly `Clone`. Raw `as_c_arg` is declined. DREAM's canonical atom identity and text access stay behind the adapter: the env-free macro helper lives only in the doc-hidden generated ABI, while compile-fail evidence rejects the non-upstream `Atom::{from_name,as_str}` spellings and the shim no longer implements equality against DREAM's raw term type. |
| `LocalPid` methods/traits and `Env::{pid,is_process_alive,whereis_pid}` | `rustler/src/types/local_pid.rs:8-89`, `rustler/src/env.rs:134-164` | **supported for normal, admitted dirty, and initialization calls.** Generated codec echo, local-only decode (remote pid is `BadArg`), caller pid, observed liveness, equality, hash, OTP's serial-then-number within-VM ordering, and process-name lookup are checked. `whereis_pid` preserves Rustler's direct/dead/name/port and remote-pid-panic edges. Initialization is bound to the real `load_nif/2` caller; dirty reads route through scheduler ownership and do not grant effects. A lightweight opaque domain retained beside the pid makes colliding values from independent in-process VMs unequal and rejects foreign liveness, encoding, and send without retaining VM registries. Upstream `Copy` is permanently incompatible with DREAM's owned identities; the shim is loudly `Clone`. Raw C conversions are declined. |
| `Reference<'a>` methods/traits and `Env::make_ref` | `rustler/src/types/reference.rs:9-63` | **supported for ordinary, dirty, and initialization calls.** The shim has Rustler 0.37.4's environment-scoped `Copy` term-wrapper shape, `Deref<Term>`, `From`/`TryFrom`, codecs, lifetime-generic checked same-arena `in_env`, and VM-owned creation. Ordinary calls mint through live `EnvOps`; initialization receives a narrow object-safe mint; dirty calls borrow the exact VM's mint for one worker arena. All use the VM's canonical local node and counter shared by DREAM reference sources. A mismatched callback arena panics; independently owned environments are classified with the permanently declined `OwnedEnv` family. |
| `Term<'a>` core, inspection, list/map/tuple/binary extensions | `rustler/src/term.rs:15-167`, `rustler/src/dynamic.rs:47-118`, and `rustler/src/types/{atom,binary,list,map,tuple}.rs` | **supported for safe normal and dirty calls.** Both use a call arena; dirty argv/results cross the thread boundary only as detached owners. `Term::decode`, lifetime-generic checked same-arena `in_env`, inspection, list/map/tuple/binary/iodata helpers, `to_binary`, `hash_internal`, `hash_phash2`, and safe standard traits are covered. `Hash` writes `hash_internal(0)` as upstream does. Internal values are VM-local; `phash2` is portable. Raw `new`/`as_c_arg` and distinct-owner movement remain absent or declined. Raw `get_erl_type` is permanently declined with a compile-time migration to `get_type`, because its return type belongs to `sys`. DREAM uses an exact ordering tie-breaker to preserve Rust's `Eq`/`Ord` law. |
| `TermType` / `dynamic::get_type` / `Term::is_*` | `rustler/src/dynamic.rs:9-118` | **supported.** All upstream variants and predicates are checked, including the default-feature partial-bitstring distinction. |
| `Binary<'a>` | `rustler/src/types/binary.rs:269-482` | **supported for the safe normal/dirty call surface.** Direct input aliases arena-rooted bytes; Rustler 0.37.4 changed iodata inspection to root and re-encode the flattened binary and added `From<Binary> for Term`, both of which the oracle checks. Conversions, `to_term`, equality/hash/borrow traits, and term helpers are covered. Checked subbinary preserves overflow/bounds errors and the rooted view: up to 64 bytes copy into small storage, while larger and nested views retain their root allocation exactly as observed through `binary:referenced_byte_size/1`. The stock/shim threshold probe covers `0/1/64/65/128`, nesting, an unaligned whole-byte input, patterned value bytes, and `binary:copy/1`. Unsafe unchecked subbinary remains absent under ADR 0009. |
| `OwnedBinary` | `rustler/src/types/binary.rs:107-267` | **supported for the exact safe surface.** Allocation/mutation/resize, conversion, release, borrow/deref, equality/hash, and collection are implemented. Upstream leaves new bytes unspecified while DREAM zero-fills, so callers must write before relying on content. Raw `from_raw` is declined. Compile-fail evidence also rejects DREAM-only `from_vec`/`from_slice` conveniences; portable code allocates with `new` and writes through `as_mut_slice`, or collects an iterator. |
| `NewBinary<'a>` | `rustler/src/types/binary.rs:478-532` | **supported for normal and dirty calls.** A call-branded owned buffer exposes immutable/mutable slices and deref, then consuming conversion freezes and roots `Binary` or `Term`. It is not a codec, resizable, or independently owned. DREAM zero-initializes and currently copies completed nonempty bytes at freeze time; callers must initialize bytes and cannot rely on storage placement. |
| Map construction/mutation and `MapIterator` | `rustler/src/types/map.rs:9-370`, `rustler/src/types/mod.rs:136-185` | **supported for the checked normal/dirty call surface.** Empty/from-array/from-pair construction, exact duplicate-key rejection, get/size/put/remove/update, `HashMap`, Range decode, and double-ended map iteration are checked, including dirty atom-key admission through D2-VM. Iterator results are normalized because OTP does not define a portable pair order. |
| Tuple and Elixir-struct free helpers | `rustler/src/types/tuple.rs:9-24`, `rustler/src/types/elixir_struct.rs:14-25` | **supported within one callback environment.** Tuple get/make and exact `make_ex_struct` / `get_ex_struct_name` behavior are compile- and stock/shim checked, including Latin-1 module atoms and `BadArg` for wrong shapes or markers. The supported source path has only call-scoped terms from the destination arena. Rustler can obtain an independently owned source through `OwnedEnv`; that owner and its distinct-environment tuple-copy shape are permanently declined. |
| Iodata (`Term::decode_as_binary`, `Binary::from_iolist`) | `rustler/src/term.rs:82-101`, `rustler/src/types/binary.rs:348-370` | **supported.** DREAM uses its OTP-pinned iodata substrate. On iodata, both Rustler 0.37.4 paths root and re-encode the flattened binary; direct binary input naturally remains that binary. The oracle checks the two flattened `abcde` results independently. |

## Environment, scheduling, resources, and declined raw APIs

| Surface | Upstream source anchor | Current state |
| --- | --- | --- |
| `Env::{error_tuple, send, whereis_pid, binary_to_term, binary_to_term_trusted}` and `env::SendError` | `rustler/src/env.rs:29-202` | **supported for the checked high-level profile.** `error_tuple`, `whereis_pid`, and local-pid `send` are supported for normal, admitted dirty, and initialization calls. Dirty query and send authority are structurally separate; dirty `send` detaches its encoded term and synchronously routes by caller home to the exact prepare/trace/commit executor used by normal calls. Initialization calls the same executor through its real load caller. These paths report dead/exiting admission through exact `SendError`, wake resident or sibling targets, preserve ordinary process trace-before-payload ordering, and use Rustler's null-message-env undefined token with no sequence SEND. Foreign-VM pids and missing effect authority reject before invoking the message encoder. Live/self/dead behavior is in the same-source oracle; caller/target exit races, token, trace, cross-home routing, shutdown, and cross-VM cases are focused-tested. The safe and unsafe ETF method signatures are supported for portable ETF in ordinary, initialization, dirty, destructor, and down-callback Envs: exact first-prefix use, trailing input, safe/trusted atom admission, nested compressed rejection, and the per-VM active/staged export-entry lifecycle (including import, `on_load`, delete, purge, and non-callable stubs) are checked. Uncompressed same-VM `LOCAL_EXT` and live magic-resource recovery are supported. Direct ETF, textual `ref_to_list`/`list_to_ref`, and generic distribution re-encoding use the same weak association; expired, foreign, stale-incarnation, and terminal identities do not recover. Raw `as_c_arg`/unsafe constructors are declined. |
| `schedule::{SchedulerFlags, consume_timeslice}` | `rustler/src/schedule.rs:5-14`; OTP behavior is separately verified in the scope/tests | **Supported.** `SchedulerFlags` has exact root/module topology and values `0/1/2`. `consume_timeslice` has checked normal 100% and dirty 100% observations, first-`Env` arity, and focused charge tests; broader cumulative sequences remain an oracle extension rather than a missing API. Unmodified dirty bodies deliberately remain run-to-completion. |
| `OwnedEnv`, `SavedTerm` | `rustler/src/env.rs:204-350` | **permanently declined.** Use explicit VM/process handles and canonical `OwnedTerm`; no handleless process-global VM is introduced. |
| `thread::{spawn, JobSpawner, ThreadSpawner}` | `rustler/src/thread.rs:7-64` | **permanently declined.** `spawn(env, body)` first captures the call-scoped caller PID, but the spawned worker then creates a handleless `OwnedEnv` and uses arbitrary-thread `send_and_clear`; `JobSpawner` exists to choose that worker. Port work to explicit host/runtime ownership. |
| `thread::is_scheduler_thread` | `rustler/src/thread.rs:66-70`; it returns `enif_thread_type() > 0`, whose normal/dirty values are in `rustler/src/sys/types.rs:299-302` | **supported.** A Rustler-only nested dispatch guard reports true in normal NIF bodies, DirtyCpu/DirtyIo worker bodies, module-load callbacks, resource destructors, and resource `down` callbacks; unmanaged host threads and direct off-slot shim calls report false. The guard is unwind-safe and `!Send`; it is not a scheduler hot-loop flag and grants no VM capability. The stock/shim same-source oracle covers every claimed context. |
| `Resource` callbacks/constants | `rustler/src/resource/traits.rs:36-64` | **supported high-level profile.** Callback-presence constants are honored. Custom destructors, process-down callbacks, and ordinary final `Drop` run through bounded scheduler-owned work with fresh no-caller environments. Raw 2.16 `dyncall` is permanently declined. |
| `ResourceArc` identity, codec, binary, monitor/demonitor | `rustler/src/resource/arc.rs:25-260`; OTP `erts/emulator/beam/erl_nif.c::{enif_alloc_resource,enif_make_resource_binary,enif_get_resource}` | **supported high-level profile.** Immutable shared identity, exact normal/dirty VM/generation/type leases, owned and borrowed codecs, stable reference behavior, mixed ownership, wrong-type/two-VM rejection, old-generation retention, dirty run-to-completion, scheduler-owned destruction, independent process monitors, and safe resource-owned binaries are supported. Small copied binary views and materialized resource-backed binary bytes deliberately lose resource identity. Encoding a resource term publishes only a weak same-VM reference association: direct ETF, `LOCAL_EXT`, textual references, and generic distribution re-encoding recover the exact allocation while it remains live, but bytes and text never retain or resurrect it. ERTS defines no supported load/upgrade allocation behavior; DREAM safely vetoes its load callback. |
| `Monitor`, registration, `#[resource_impl]`, `resource!` | `rustler/src/resource/monitor.rs:3-30`, `rustler/src/resource/registration.rs:16-243`, `rustler/src/resource/mod.rs:15-39`, and `rustler_codegen/src/resource_impl.rs:6-84` | **supported Rust source surface.** Transactional registration propagates destructor/down callback metadata. `Monitor` matches Rustler's opaque, `Copy`, `Clone`, `PartialEq` surface and dropping it is inert. Its operational identity remains exact across resources and VMs while the registry uses DREAM's canonical `VmIdentityDomain`. Monitoring, independent demonitoring, target-exit callback delivery, destruction cancellation, and exact callback context are operational. Raw C constructors/arguments/open-resource calls are declined. |
| `sys`, `wrapper`, C-facing `codegen_runtime`, `Term::get_erl_type`, `dynamic_resource_call` | `rustler/src/{sys.rs,wrapper.rs,codegen_runtime.rs}`, `rustler/src/term.rs:142-148`, and `rustler/src/resource/arc.rs:174-196` | **permanently declined.** `get_erl_type` returns raw `sys::ErlNifTermType`; use safe `Term::get_type` / `TermType`, with a compile-fail proof preserving that migration. Use the high-level shim or port to DREAM-native APIs for the rest. No public `NIF_TERM`, `NIF_ENV`, `ErlNif*`, `enif_*`, dynamic `.so`, or C resource-call compatibility is planned. |

## The baseline: what landed

An unmodified Rustler NIF crate **within the matrix's supported subset** (`use
rustler::...`, `#[rustler::nif]`, `rustler::init!`) compiles through the shim
and runs on DREAM. A DREAM build injects `[patch.crates-io] rustler = {
path = ... }`; the shim carries package name `rustler` and version 0.37.4 so a
consumer's compatible dependency binds. `#[nif]` lowers to DREAM's `#[bif]`
(ADR 0003: `#[bif]` stays the canonical surface), and `init!` registers a
module-keyed `load_nif` interception so the wrapper module's `-on_load` commits
without any `.so`. This is not yet a claim that arbitrary unmodified Rustler
0.37 source compiles.

The retained corpus is `examples/ported-nif/`, with one unchanged
`native/rustler/src/lib.rs` for stock Rustler and the DREAM shim. Earlier
paired certification compared its value results as ETF bytes. The current
`cargo xtask check-rustler-oracle` command runs the retained stock side in
`preflight`; current-runtime agreement still requires the assembled DREAM consumer
and its matching probes via `cargo xtask check-rustler-oracle --dream-executable <path>`.
The linked consumer supplies the focused current activation evidence described
above. This distinction preserves the historical source certification without
treating it as a new runtime run.

| Piece | State | Where |
| --- | --- | --- |
| Package/[patch] identity, package `rustler` 0.37.4 | **supported** | `crates/dreamvm-rustler-shim/`; exact-pin compatibility is proven by the checked ported-NIF assembly. |
| Bounded `#[nif]` / `init!` lowering to `#[bif]` | **supported for the itemized high-level type profile** | Normal and D2-VM dirty semantic argument/return/panic conversion, D2-process reads and local-pid send, D2-resource construction/codecs, registration-before-load-callback behavior, resource callbacks, monitoring, safe resource binaries, and the itemized VM-local ETF semantics are checked. Aggregate identity ordering is covered by the unchanged-input differential; post-teardown behavior is covered by the focused DREAM terminal matrix because stock Rustler cannot retain values beyond VM teardown. |
| Module-keyed `load_nif` interception without `.so` | **supported** for owned linked functions, resources, or callbacks | Loaded state is per VM and exact pending/current/old generation; direct initial load, registration and callback rollback, stale finalization, reload, unsupported upgrade, old-code rejection, apply rejection, abort, delete, rollback, and purge are covered. Bare empty declarations remain unsupported. |
| Rustler-local ordinary codec paths | **supported** | Checked examples cover application codecs plus primitives, containers, options/results, maps, ranges, paths, truthiness, Erlang options, binaries, and identities. Derives and feature modules remain itemized above. |
| Safe `Binary<'a>` and `OwnedBinary` paths | **supported** | Direct/iodata input, whole-byte typed decode with exact partial-bitstring rejection, term/ownership conversion, mutation/resize/release, safe traits, and checked subbinary bounds/root retention are checked. Raw/unchecked paths remain declined or absent. |
| Normal and dirty `Term<'call>` arenas | **supported for safe call-scoped shapes** | A `Copy`, invariant handle supports semantic returns, lifetime-generic checked same-arena `in_env`, inspection, and list/map/tuple/binary/iodata helpers. Dirty calls detach transport on both sides of the worker boundary; independently owned environments and application-created thread-transfer shapes are rejected. |
| Normal and D2-VM dirty fallibility/return outcomes | **supported for the checked call surface** | `NifResult<T>` success, all five `Error` variants, `Return`, aliases, `OwnedBinary`, and exact panic conversion run semantically inside the call arena. Dirty atom-dependent outcomes borrow the selected VM only for the worker call. |
| Dirty selection: `Normal`/`DirtyCpu`/`DirtyIo` | **supported** for checked unchanged scalar, call-scoped, codec, serde, process-query/send, resource, and fallible bodies | Final option wins; synthesized ignored token preserves stock run-to-completion. Admission is bounded by `BlockingPoolAccounting` (`pool_size + 64` on Tokio, `4 + 64` on fallback pool) and raises catchable `error:system_limit` on saturation. D1 owns scheduler-to-worker transport and a semantic worker arena; D2-VM adds recursive Atom, direct Rustler Error, reference minting, and portable ETF; D2-process adds caller/local-pid domain, read-only scheduler queries, and a separate local-pid NIF-send effect; D2-resource retains and installs exact-generation authority through detachment. |
| Same-source corpus and differential mechanism | **retained; broader current-runtime qualification remains open** | `examples/ported-nif/` retains the original source and probes. `cargo xtask check-rustler-oracle` runs the stock oracle in `preflight`; `cargo xtask check-rustler-oracle --dream-executable <path>` runs the full stock-vs-assembled-DREAM differential against the built consumer. |

### Current proof boundary

The support labels above are bounded by concrete checks rather than inferred
from similarly shaped DREAM types:

| Evidence | What it proves | What it does not prove |
| --- | --- | --- |
| `examples/ported-nif/native/rustler/src/lib.rs` plus `lib/ported_nif.ex`, retained by `cargo xtask check-rustler-oracle` | Earlier same-source stock/shim certification covered application codecs, all eight derives, return/error semantics, ordinary codec families, exact map helpers and duplicate rejection, double-ended `MapIterator` cursor laws, list/tuple/binary/iodata helpers, `NewBinary`, inspection, panics, scheduling, direct terms, and normal-call resource construction/owned+borrowed decode/mutation/identity/wrong-type/cross-process ownership. Its dirty probes cover `Term`, `Binary`, `Reference`, `LocalPid`, caller/liveness/name queries, self/sibling/dead local-pid send, `ResourceArc` construction/owned+borrowed decode/return, a borrowed application decoder, recursive atoms, atom-independent and atom-bearing Serde, all five `Error` variants, fresh references, safe/trusted ETF, and panic recovery. The D2 value body runs through direct MFA, a captured external fun, `apply/2`, and `apply/3`; a nested `maps:update_with/3` call uses `&Native.dirty_vm_error/1` to prove that an atom-returning DirtyIo callback retains the exact-VM handoff through the higher-order continuation. The first Native call is a dynamic resource constructor, pinning wrapper autoload, `on_load`, retry, and capability installation before any direct native dispatch. Stock-Rustler/DREAM-shim-only legs additionally compare load-callback references, caller codec/liveness, direct and registered-name lookup, atom create/existing lookup, `error_tuple`, self-send, atom-bearing Serde, direct repeated load/applied-load rejection, the broader high-level Serde table, unchanged `rustler_logger` delivery, a scheduler-owned custom destructor's reference/ETF/process-query/send capabilities, safe resource binaries across selected windows, copied/retained thresholds, send, dirty calls, panic, materialization, final ownership, and generation replacement, same-source `LOCAL_EXT` and weak resource-reference recovery in ordinary, dirty, destructor, and process-down contexts, plus one realistic stateful resource that composes mutation, retained-binary decoding, monitor/down, demonitor, and final destruction. | Cross-environment terms, raw APIs, and post-VM-teardown behavior. Focused DREAM tests own exact-VM, foreign, expired, stale-incarnation, terminal, and generic-distribution cases that stock Rustler's one-VM process cannot always express. ERTS's undefined, assertion-protected initialization allocation is source-verified and DREAM's load-callback veto is locally tested instead of executed as a stock oracle. |
| `crates/dreamvm-cli/tests/dream_local_ext_diff.rs` | One unchanged BEAM probe creates separate runtime-local encodings on pinned OTP and DREAM, then compares their semantics: nested internal pid/port/reference round-trip, compressed local round-trip, corrupt wrapper-hash rejection, and both `local`/`deterministic` conflict orders. It deliberately never compares the opaque runtime-local bytes. | Foreign/two-VM, restart, stale-incarnation, and terminal-runtime rejection. Those require capabilities a stock one-VM escript cannot express and remain covered by focused DREAM ETF tests. |
| `tests/external-consumers/rustler-feature-*` and `rustler-allocator-declined` under `cargo xtask check-sdk-consumer` plus the conditional BigInt UI contract | Default and explicit consumers unify the exact safe 0.37.4 feature set and NIF-version chain; root and `types` BigInt paths are absent by default and present with `big_integer`; the serde module/root paths are present only in the explicit consumer; the resolved shim version is exact; Cargo resolution rejects the absent ERTS-backed `allocator` feature. | Runtime conversion behavior or a selectable C ABI. |
| `crates/dreamvm-rustler-shim/tests/{nif_ui,init_ui,call_arena_ui,resource_ui,surface_ui}.rs` | External-facade compile behavior for macro grammar, semantic normal/dirty conversion including borrowed application codecs, resources, safe `make_binary`, monitor/demonitor methods, and serde, lifetime/thread/cross-call exclusion, malformed options, and loud init rejection. Negative surface cases keep `OwnedEnv`/`SavedTerm`, worker spawners, raw C modules, `EnifAllocator`/`Nif`, NIF-2.16 dynamic resource calls, `make_binary_unsafe`, DREAM-only Atom/OwnedBinary conveniences, DREAM's dirty-capability constructors and binders, and unrelated implementation types unreachable. The `make_binary` selector rejects an unrelated captured slice at compile time. | Runtime load/destructor/monitor lifecycle and unshipped generated/feature families. |
| `crates/dreamvm-rustler-shim/tests/smoke.rs`, shim unit tests, and scheduler query/effect tests | Generated module/name/arity/cost metadata, Env-pole selection and root promotion, exact normal semantic outcomes and Latin-1 limits, dirty worker rehydration for terms/borrows/references/fallibility/panic/resources, exact-VM atom/reference/ETF admission, exact old/current resource generations, wrong-type/two-VM resource rejection, magic-reference identity/final Drop, admitted query-only authority, separately admitted send authority, two-scheduler caller/domain/liveness/name/send routing, process-bound initialization atoms/pids/liveness/name/send/Serde, exiting-caller rejection with body completion, pre-encode unsupported off-slot and foreign-domain rejection, wake/closure behavior, run-to-completion, saturation, and helper units. Shared executor tests cover target exit races, waiting wakeup, trace-before-payload ordering, and undefined/no sequence-token propagation. | Stock compatibility unless the same case also appears in the ETF oracle. |
| (test removed: `rustler_consume_timeslice_charges_the_live_process_budget`; its `rustler_consume_timeslice` fixtures remain in `crates/dreamvm-interp/src/tests.rs`) | Production Env-registration dispatch; descriptor-plus-body ownership; 100%, 90+10, four 25%, 1%, low/high clamp, and fallible normal paths against one live process budget. | A stock differential for every sequence; the current stock corpus directly checks only normal and dirty 100%. |

## Detailed dependency and design notes

The census above is the status ledger. The sections below retain the design
reasoning and dependency order for partial/design-gated families. Per
[scope and completeness](../stewardship/scope-and-completeness.md), completion
leaves no item merely design-gated. No callback, feature, or option may be
silently ignored.

Items are ordered by dependency and value. The existing `ported-nif` corpus and
compatibility matrix expand with each slice; they are not replaced by a second
ledger.

## 1. `Atom` and the `atoms!` macro

State: **supported except the named representation/raw boundaries**. Root atom
codec use, exact built-ins, truthiness, one-way Atom/Term equality, macro
expression/panic behavior, and the safe normal-process Env methods are checked.
The exact `Copy` handle is a permanent representation boundary, as is raw
`as_c_arg`.

Rustler's `Atom` (`rustler/src/types/atom.rs:10-152`) is a copyable atom handle with
`Atom::from_str(env, s)` / `Atom::from_bytes(env, bytes)` constructors,
`Encoder`/`Decoder` impls, and `PartialEq<Term>`. The workhorse is the
`atoms!` macro (same file): it generates `OnceLock`-cached functions returning
`Atom`s, initializing all siblings on first call inside a throwaway
`OwnedEnv::new().run(...)`. Nearly every real Rustler crate uses
`rustler::atoms! { ok, error, ... }` for its return vocabulary.

DREAM's shipped mapping keeps identity env-free as
`erly_symbols::Atom`, while the shim's own call-scoped codec owns VM admission.
The macro is
expanded by the shim itself on DREAM builds (unmodified source calls
`rustler::atoms!`, and
`[patch]` makes that the shim's `atoms!`), so the shim's `macro_rules!` can
expand to env-free `erly_symbols::Atom` interning with the same `OnceLock`
shape: no `OwnedEnv` needed. When that Atom is encoded, the ordinary call
admits its canonical UTF-8 name through the current VM atom table before
rooting the term. Thus one cached accessor can serve two in-process VMs while
each applies its own quota and existing-atom membership. Focused two-VM/quota
tests and the stock/shim `binary_to_existing_atom` probe pin the boundary.

Custom macro expressions are evaluated once in declaration order when the
first sibling is accessed. DREAM validates Rustler's Latin-1 and 255-codepoint
contract before env-free interning. A bad expression panics at the same point,
leaves later expressions unevaluated, and lets the next access retry the whole
initializer. The stock/shim leaf probe covers this sequence. `Atom` is
automatically `Send + Sync`; `PartialEq<Term>` exists only in the upstream
direction, and the reverse comparison receives a compile-time diagnostic.

The constructor forms taking an `Env` parameter route Latin-1 bytes through
the live VM atom table. Existing-only lookup never inserts, more than 255
codepoints is `BadArg`, table exhaustion raises `system_limit`, and
`Term::atom_to_string` exposes the canonical Unicode spelling. A normal Env
uses the calling VM directly; a dirty Env borrows the exact VM capability only
inside its worker arena. Initialization routes through the exact load caller's
bounded VM capability.

## 2. Faithful semantic normal and D2-VM dirty returns

State: **supported for the checked normal and dirty call surface**. The same-source oracle covers ordinary
values, aliases, `NifResult`, all five `Error` variants, `Return`,
`OwnedBinary`, and exact `nif_panicked` conversion for decode, body, and encode
panics. Dirty calls run the same semantic fold inside the worker-local arena
and borrow D2-VM for atom-dependent results.

Ground truth from `rustler/src/error.rs:9-57` and
`rustler/src/codegen_runtime.rs:24-59` (`NifReturnable::into_returned`): the
two return-shaped variants are genuine *returns*, not raises:

- `Error::Atom(s)` makes the NIF return the **bare atom** (`NifReturned::Term`
  of the encoded atom). Note: the `Debug` impl in the same file prints it as
  `{error, s}`, which is misleading; the returned value is the atom alone.
- `Error::Term(t)` makes the NIF return the tuple `{error, t}`.

The `#[nif]` lowering hands raw arguments and a raw result to `#[bif]`, then
owns Rustler conversion inside one higher-ranked Env scope. It decodes through
`Decoder`, invokes the unchanged body, and calls a safe internal analogue of
Rustler's `NifReturnable`. `Error::{RaiseTerm,Term}` carry the exact
`Box<dyn Encoder>` payload and encode with that live Env. Return-type aliases
need no syntax recognition. A direct `From<Error> for Exception` remains only
for dirty/transitional non-semantic contexts and rejects term payloads loudly;
normal shim-lowered NIFs never take that path.

## 3. Dirty NIFs: compose scheduling and fallibility

State: **supported** for the oracle-covered `Normal` / `DirtyCpu` / `DirtyIo`
selection, scalar/owned and call-scoped values, application codecs, fallible
outcomes, recursive atoms, atom-dependent serde, reference minting, portable
ETF, process queries/send, resources, and Rustler's last-option-wins parsing.
VM-local ETF identity semantics use the same exact domain in admitted dirty
calls as in ordinary calls: hash-validated `LOCAL_EXT` and live weak resource
recovery are supported by the unchanged-source corpus and focused multi-VM
tests. Independently owned environments are permanently declined with
`OwnedEnv`, while `in_env` keeps its generic source shape and checked
same-callback behavior.
Retrofitting cooperative cancellation into an unmodified body is
**permanently declined**.

Dirty `ResourceArc<T>` construction, owned/borrowed arguments, and returns use
the same semantic lowering as other codecs. The interpreter resolves and owns
the exact loaded-resource generation before admission; the worker installs it
only around decode/body/encode/detach. Type aliases therefore behave like their
resolved resource types rather than depending on macro syntax inspection.

Rustler's dirty support is a scheduling flag only: `SchedulerFlags::DirtyCpu /
DirtyIo` (`rustler/src/schedule.rs:5-9`) passed via
`#[nif(schedule = "DirtyCpu")]` (`rustler_codegen/src/nif.rs:8-108`). The NIF
body is an ordinary function; BEAM
dirty NIFs run to completion and are not cancellable.

The shim resolves repeated options with Rustler's last-value-wins behavior. A
final `Normal` stays on the scheduler; final `DirtyCpu`/`DirtyIo` values map to
`#[bif(schedule = "dirty_cpu"/"dirty_io")]`. DREAM's dirty `#[bif]` contract
differs in the body: it takes owned arguments plus a **trailing `token:
CancelToken` parameter** (`dreamvm-bif-macro`'s documented dirty contract).
The `#[nif]` lowering synthesizes an outer function that accepts and ignores
the token, then calls the user's body unchanged. Ignoring the token is not a
cheat: it reproduces stock-BEAM semantics exactly (a dirty NIF whose caller
dies still runs to completion; the result is discarded), so the dual-run
contract holds. What it costs is DREAM's own cancellation lever for these
particular BIFs, which native-authored dirty `#[bif]`s keep. Unlike stock
BEAM which queues dirty NIF calls without an admission cap, dispatch
admission is bounded by `BlockingPoolAccounting` (`pool_size + 64` on Tokio,
`4 + 64` on fallback pool) and raises catchable `error:system_limit` on
saturation per `docs/stewardship/resilience.md`.

The same-source differential corpus covers dirty-CPU and dirty-IO scalar
success, last-option-wins scheduling, timeslice no-op behavior, and unchanged
run-to-completion through stock Rustler, DREAM's shim, and the hand-written
DREAM twin. D1 additionally detaches argv on the scheduler, rehydrates one
branded arena on the worker, runs `Decoder`, the unchanged body, and
`NifReturnable` there, then immediately detaches the selected result or
exception. D2-VM captures the selected VM at marked dispatch, then lends only
atom admission/existing lookup, reference minting, and portable safe/trusted
ETF decoding to that arena. The same-source stock/shim leg exercises recursive
`Atom`, all five `Error` variants, atom-bearing `SerdeTerm`, fresh references,
ETF consumed lengths, panic recovery, and direct MFA, external-fun, `apply/2`,
and `apply/3` invocation. A nested `maps:update_with/3` call uses
`&Native.dirty_vm_error/1` with value `1` and requires the resulting map value
to be `dirty_vm_atom_error`, proving that the dirty callback retains D2-VM
through the higher-order continuation. Focused tests cover two-VM quota
isolation, missing binding, saturation, and queued/running completion drops.
The caller-death claim is compositional: the process owner separately proves
that fatal exit drops its installed `pending_trap`, while those completion-drop
tests prove that dropping the Rustler trap handle does not cancel the detached
body. Canonical host atom identity never substitutes for admission against the
selected VM's quota.

Attribution note for precision: the shim scope doc and the 2026-07-18 decision
record "dirty-cancellation semantics" as a non-goal citing ADR 0025. ADR
0025's own text does not name cancellation; what it fixes is the Rust-native
boundary itself. Read the recorded non-goal as: *retrofitting cancellation
into unmodified Rustler bodies* is out: a body that does not know about the
token cannot be given cancellation points. The compile-gap fix above does not
touch that.

## 4. The rest of the leaf-type surface

State: **supported as itemized**, with named representation caveats and
permanent ownership boundaries. The table names the method-level proofs; the
census above is authoritative when a shorthand here could sound broader.

| Rustler API (0.37.4 source) | DREAM substrate | Read |
| --- | --- | --- |
| `LocalPid` (`rustler/src/types/local_pid.rs:8-89`) | canonical `erly_symbols::Pid` plus a lightweight VM-domain token; ordinary `EnvOps` supplies local validation, liveness, process-only name lookup, and exact NIF delivery; dirty calls receive the same domain plus scheduler-owned read queries and a separate send effect; initialization receives the real load caller through a bounded adapter | **Supported for normal, admitted dirty, and initialization calls** for codec echo, local-only decode, caller PID, liveness, equality/hash/order, `Env::whereis_pid`, and local-pid `Env::send`. Direct/registered/missing/dead/non-pid/port/remote behavior is source- and differential-checked, including the remote-pid `nif_panicked` edge. Foreign retained values compare distinctly and are rejected by encoding, liveness, and send. Upstream `Copy` is a permanent representation boundary; the shim is `Clone`. Raw C conversions are declined. |
| `Reference<'a>` (`rustler/src/types/reference.rs:9-63`, a `Term` wrapper; `Env::make_ref`) | environment-scoped `Term<'a>` plus ordinary-call `EnvOps`, initialization's bounded process/VM capability, or D2-VM's borrowed mint | **Supported for ordinary, dirty, and initialization calls.** These contexts support the exact lifetime/`Copy`/`Deref<Term>` shape, conversions, codecs, lifetime-generic checked same-arena `in_env`, and VM-owned creation. Passing a distinct callback arena panics. A separately owned environment is unavailable with the permanently declined `OwnedEnv` family. |
| `MapIterator` (`rustler/src/types/map.rs:281-345`; double-ended, paired forward/reverse cursors) | Shim-local eager pair snapshot over sorted-map and HAMT views | **Supported for normal and dirty calls.** The iterator preserves stable forward/reverse cursor laws within each instance and yields each pair once under mixed traversal. Construction is O(map size). Upstream does not promise a portable map pair order, so cross-runtime source and the differential corpus keep results independent of visitation order. |
| `Binary<'a>` decode / `Binary::from_term` (`rustler/src/types/binary.rs:310-331,442-446`) | whole-byte `BinaryData` borrowed through the call arena | **Supported.** NIF 2.15 classifies both binaries and partial bitstrings as Rustler `TermType::Binary`, but `enif_inspect_binary`, `Term::is_binary`, and the typed decoder accept only whole-byte binaries. The unchanged `checksum(Binary<'_>)` corpus checks exact `badarg` with no body result for copied 511-bit and retained 513-bit partial values on stock Rustler, the shim, and the native `&[u8]` twin. |
| `Binary::make_subbinary` (`rustler/src/types/binary.rs:391-419`) | a rooted call-arena term over a private shared byte window | **Supported.** Checked addition, bounds, `badarg`, byte views, source-drop lifetime, and nested root ownership match. OTP copies ranges through 64 bytes and retains the root refcounted allocation above that threshold; the stock/shim probe checks `0/1/64/65/128`, nested and unaligned whole-byte views, patterned content, and the `binary:copy/1` escape. The unchecked unsafe variant is absent under ADR 0009. |
| `OwnedBinary` mutation (`rustler/src/types/binary.rs:107-267`) | shim-owned growable buffer | The safe method and standard-trait surface is supported as itemized above. |
| `NewBinary<'a>` (`rustler/src/types/binary.rs:478-532`; write-in-place then freeze) | call-branded owned bytes plus the call arena | **Supported for normal and dirty calls.** Root/module paths, slices/deref, consuming `Binary`/`Term` conversion, mutation, zero length, lifetime, and non-codec traits are checked. DREAM zero-initializes and currently copies completed nonempty bytes at freeze time; those representation details are not portable promises. |
| `Term::decode_as_binary` / `Binary::from_iolist` (`rustler/src/term.rs:82-101`, `rustler/src/types/binary.rs:348-371`) | DREAM's iodata decoder plus call arena | **Supported**, including Rustler 0.37.4's flattened-binary term/encoding behavior. |
| `Term::{to_binary, hash_internal, hash_phash2}` and Rust `Hash` | DREAM's option-free ETF encoder and the existing differential-tested `phash2` implementation; a shim-local structural hash for the VM-local contract | **Supported with the map-byte caveat.** `to_binary` returns fresh version-prefixed ETF and round-trips the same value; non-map corpus terms match local BEAM bytes, while the large-map probe compares decoded value because OTP may emit HAMT order and DREAM term-sorts. `hash_phash2` is exact portable `erlang:phash2/1`, and `Hash` writes `hash_internal(0)` as upstream does. Internal numeric values are explicitly not cross-runtime/version promises. |
| `types::elixir_struct::{make_ex_struct,get_ex_struct_name}` | exact map helpers plus the live Latin-1 atom constructor | **Supported for ordinary calls.** Construction produces the one-entry `__struct__` map; inspection rejects non-map, missing, and non-atom markers with `BadArg`. |
| `BigInt` (`rustler/src/types/big_int.rs`, `big_integer` feature) | `Term::bigint`; `num_bigint` is already in-tree (`dreamvm-nif` uses it for u64/i128 encoding) | **Supported** for the checked feature-enabled `types::BigInt` argument/return path and root alias; module topology is present. |
| `path`, `truthy`, `ErlOption` (`rustler/src/types/{path,truthy,erlang_option}.rs`) | Rustler-local codec helpers | **Supported** with exact wire semantics and differential cases. |
| `serde` integration (`rustler/src/serde/`, `serde` feature) | the shipped shim-local `Encoder`/`Decoder` bridge plus the exact-VM atom capability | **Supported for normal, dirty, and initialization Envs.** Feature topology, the conversion table, borrowed values, errors, wrapper panics, atom-independent and atom-bearing dirty values, and initialization round trips are checked. |

Second caveat, applying to the whole table: every row is only "done" with a
ported-nif corpus extension exercising it on both runtimes. The table's effort
figures include that.

## 5. The env-threaded `Encoder`/`Decoder` bridge (the crux)

State: **supported for generated normal/dirty conversion and the itemized
codec families**. The call arena, exact direct value layer, generated
argument/return conversion, derives, helpers, resources, and feature codecs
have landed. Lifetime-generic `in_env` rebrands only within the checked
callback arena. The distinct-owner copy branch is classified with the
permanently declined handleless environment family.

This is the spine of everything left in the derive and custom-codec space.
Rustler's codec is env-threaded, lifetime-bound, and return-based:

- `trait Encoder { fn encode<'a>(&self, env: Env<'a>) -> Term<'a>; }` and
  `trait Decoder<'a>: Sized + 'a { fn decode(term: Term<'a>) ->
  NifResult<Self>; }` (`rustler/src/types/mod.rs:47-52`).
- `Term<'a>` is a copyable `(NIF_TERM, Env<'a>)` pair whose lifetime is made
  *invariant* through the env's `PhantomData<*mut &'a u8>` brand
  (`rustler/src/term.rs:15-57`, `rustler/src/env.rs:29-45`): the whole safety
  story is "a term cannot leave its env".

The pre-cutover codec was owned and sink-based: `Encode::encode(&self, &mut
TermBuilder)` pushes into a sink, `Decode`/`DecodeRef` pull from a `TermRef`,
and `dreamvm_term::Term` is owned and lifetime-free
(`crates/dreamvm-nif/src/traits.rs`).

The current codec prepares `SelectedEncodeRecipe` values with canonical owned
roles and a destination plan; decoding borrows an explicitly qualified source.
The old owning `dreamvm_term::Term` and `DecodeRef` APIs are retired. The
current API contract is recorded in [dreamvm-nif](../crates/dreamvm-nif.md).

The following arena construction notes describe the pre-cutover implementation,
not a remaining owning-term backend or an alternative runtime authority.
The prior owned phantom-`Term` proposal is superseded. The retired owning `Term`
has clone/drop behavior and cannot preserve Rustler's `Copy` handle contract by
adding a decorative lifetime. The selected direction is a safe, append-only,
call-scoped arena: it owns every incoming or constructed DREAM term, while the
shim's invariant `Term<'call>` is a copyable handle into stable arena storage.
Construction, argument decode, the user body, return/error encoding, and final
promotion execute under one higher-ranked call lifetime. The promoted result
is lifetime-independent, so safe Rust prevents `Env<'call>`, `Term<'call>`,
`Binary<'call>`, or a decoder borrow from escaping arena destruction.

The foundation now has its first public consumer. It uses fixed-size chunks of
`OnceLock<Term>` roots joined
by append-only `OnceLock<Box<Chunk>>` links. Owned input or constructed roots
move into the cells; growth therefore neither invalidates handles nor rebuilds
binary, list, map, or other term backing. A higher-ranked scope driver supplies
an invariant per-call brand, and a branded completion sink records only the
selected root location. Once the body ends, consuming the arena moves that
root into the lifetime-independent result without cloning it. Unselected roots
drop on normal completion or panic. The arena family and public handle are
`!Send` and `!Sync`, preserving `dreamvm_term::Term`'s scheduler-local
contract. Direct normal Term arguments clone the owning raw argument and move
that clone into the arena; dirty calls move already-detached argv into a fresh
worker arena. In that retired implementation, `unsafe-arena` builds preserve
shared compound backing, while the safe fallback may rebuild compound values.
Generated normal
and dirty paths use an Env pole even without a source `Env`, promote one direct
return, and catch body/completion panic as `nif_panicked`. No `unsafe` or
raw-pointer ownership step is involved. No supported shim API creates an
independently owned destination arena.

Three connected areas define the bridge; the first two foundations now have
bounded shipped slices:

**(a) The `Term<'call>` handle and call arena.** The public invariant `Copy`
handle, direct normal argument rooting, same-call `get_env`/`in_env`, and direct
return promotion are checked. `Term::decode` and arena-backed raw
construction/access now support the direct value codecs. `in_env` accepts
independent source and destination lifetimes for source compatibility, then
rejects a distinct callback arena before rebranding. All term-producing APIs
root their result in the same arena. Borrowing decoders such as
`Binary<'call>` continue to alias rooted backing rather than adding another
clone merely to simplify the implementation.

**(b) `Env` and its verbs.** `#[nif]` recognizes `Env` only in the first Rust
parameter, excludes it from BEAM arity, and supplies an invariant-lifetime call
capability for `schedule::consume_timeslice`. A normal Env also names the
direct-Term arena and the shipped caller-pid, local validation/liveness, atom,
fresh-reference, process-name-lookup, and send capabilities. Dirty Env carries
a no-op timeslice capability, one worker-local term arena, D2-VM's borrowed
atom/reference/portable-ETF view, and D2-process caller/domain plus read-only
scheduler queries and a separate local-pid send effect. Dirty resource codecs
instead borrow the selected module generation directly. Initialization has its
private load-info arena, registration, and a callback-bounded view of the real
load caller and exact VM. That view supplies atoms, references, local-pid
identity/liveness/name lookup/send, portable ETF, and atom-bearing Serde
without exposing `EnvOps` or a process table. Resource allocation remains
separately gated. Destructor and resource-down callbacks use a fresh bounded
no-caller environment; independent resource monitor tokens are operational.

With the arena and brand in (a) settled, `Env<'call>` becomes the broader
call-context handle carrying whatever call-scoped capability the remaining
verbs need. The core
surface is `error_tuple`, `send`, `whereis_pid`, safe/trusted
`binary_to_term`, and the token `Encoder` demands (`rustler/src/env.rs:29-202`).
Extension impls add caller PID/liveness, fresh references, resource
registration, and resource monitor/demonitor
(`rustler/src/types/{local_pid,reference}.rs` and
`rustler/src/resource/{registration,arc}.rs`).
`error_tuple` and encode support need no VM access. Ordinary `whereis_pid` uses
`EnvOps`'s existing whereis, canonical-local-pid, and liveness operations;
dirty `whereis_pid` reaches the same scheduler-owned state through typed
queries, while initialization delegates through its bounded caller adapter.
No parallel registry or global shortcut was added. Normal, dirty, and
initialization `send` share a local-pid NIF executor because BEAM `!` has
different failure and sequence trace semantics. Dirty calls reach that
executor through a typed synchronous effect route keyed by caller home;
initialization calls it through the active load caller. Neither path receives
a general host effect handle. DREAM's call-scoped `EnvOps` also has caller PID
and general process effects.
ETF parsing now uses a narrow VM-owned decoder shared by ordinary,
initialization, and dirty Envs. It accepts portable ETF and hash-validated
same-VM `LOCAL_EXT`. Rustler resource monitoring uses the resource domain's
independent per-allocation registry and scheduler-owned callback queue, not a
general process-table capability on `Env`. Fresh-reference creation
uses ordinary `EnvOps`, initialization's bounded process/VM capability, or
D2-VM's call-bounded mint; none uses an ambient VM. Future resource support
must supply capabilities separate from the landed query and send slices
without widening the arena into ambient authority. The `#[nif]`
lowering supplies the D1 codec arena through detached scheduler-to-worker
transport and exact VM/process authority only at marked dispatch.
The first-parameter detection and normal `wants_env` lowering are now proven;
extending the handle must preserve that call-only boundary.

**(c) Trait bridging under coherence.** Landed for normal and D1 dirty NIFs. The shim
now defines the exact `Encoder`/`Decoder<'a>` traits and explicit direct value
impls for `Term`, references and sized boxes, primitive widths, strings,
ordinary containers and helper types, `Atom`, `Binary`, `LocalPid`,
`Reference`, and `BigInt`. Focused tests pin the non-obvious upstream behavior,
including improper-list panic and numeric coercion edges. A blanket
`impl<T: dreamvm_nif::Encode> Encoder for T` would be legal, but must not be
used: it would freeze DREAM codec semantics onto every type, overlap future
exact Rustler implementations, and already gets numeric edge behavior wrong.
Rustler-local primitive and container families need explicit implementations
and differential cases. The reverse direction remains an orphan-rule trap, so
the landed `#[nif]` lowering no longer asks `#[bif]` to decode or encode
Rustler NIF values. It gives normal `#[bif]` glue raw terms and dirty glue
detached owned terms, then runs
`Decoder` argument conversion and semantic `NifReturnable` conversion inside
one live call arena. Application-defined codecs consequently compose without
the macro inspecting type names. Rustler-specific coercions, errors, and wire
semantics stay in these shim-local traits and glue. The ordinary
[`dreamvm-nif` codec](../crates/dreamvm-nif.md) remains DREAM's native SDK
contract; generally useful low-level term cursors may be added there, but it is
not globally changed to emulate Rustler.

Feature-gated codecs are landed consumers of this seam.

## 6. The derive ecosystem

State: **supported**. All eight derives target the section 5 traits and are
covered by compile-pass/fail tests plus the same-source three-leg oracle.

Real Rustler crates lean on these derives for their argument and return types
far more than on hand-written codec impls. They live in `rustler_codegen`
0.37.4 (re-exported through `rustler`) and expand to `Encoder`/`Decoder` impls
(`rustler_codegen/src/encode_decode_templates.rs`). On DREAM builds the shim's
same-named proc-macro derives expand instead, exactly like `#[nif]` does.

Per-derive read (source: `rustler_codegen/src/`):

| Derive | Wire shape | Current proof |
| --- | --- | --- |
| `NifMap` (`rustler_codegen/src/map.rs:8-128`) | named struct <-> map with atom field keys | Compile and three-leg differential coverage. |
| `NifTuple` (`rustler_codegen/src/tuple.rs:8-135`) | named/tuple/unit struct <-> fixed-arity tuple | Compile and three-leg differential coverage. |
| `NifRecord` (`rustler_codegen/src/record.rs:9-181`) | named/tuple/unit struct <-> `{tag, fields...}` tuple via `#[tag = "..."]` | Compile and three-leg differential coverage. |
| `NifStruct` (`rustler_codegen/src/ex_struct.rs:9-180`) | named struct <-> Elixir struct: map plus `__struct__` atom (module from `#[module = "..."]`) | Compile and three-leg differential coverage. |
| `NifException` (`rustler_codegen/src/ex_struct.rs:9-180`, exception flag) | as `NifStruct` plus `__exception__` | Compile and three-leg differential coverage. |
| `NifUnitEnum` (`rustler_codegen/src/unit_enum.rs:9-128`) | unit variants <-> snake_case atoms | Compile and three-leg differential coverage. |
| `NifTaggedEnum` (`rustler_codegen/src/tagged_enum.rs:10-340`) | unit variants as atoms; tuple variants as `{tag, values...}`; named variants as `{tag, map}` | Mixed-shape compile and three-leg differential coverage. |
| `NifUntaggedEnum` (`rustler_codegen/src/untagged_enum.rs:8-99`) | one-field newtype variants; try each decoder in declaration order | Compile and overlapping-decoder three-leg differential coverage. |

The ported-NIF corpus keeps the generated decoders and encoders on all three
legs. That coverage makes "matches Rustler" a checked claim rather than an
intention.

## 7. Resources: `Resource` and `ResourceArc`

State: **supported high-level profile**. Registration, the load callback
transaction, normal/dirty values and codecs, scheduler-owned custom
destructors and process-down callbacks, monitoring, and safe resource binaries
have landed. Weak local ETF payload recovery is integrated through direct ETF,
textual references, and generic distribution re-encoding on the exact VM
identity domain.
ERTS defines no supported allocation
behavior in load/upgrade contexts; DREAM's safe load-callback veto is a
boundary, not an unfinished feature.

Rustler's model (`rustler/src/resource/traits.rs:24-63`,
`rustler/src/resource/arc.rs:16-260`, and
`rustler/src/resource/registration.rs:16-243`; `#[resource_impl]` in
`rustler_codegen/src/resource_impl.rs:6-84`):

- `trait Resource: Sized + Send + Sync + 'static` with opt-in callbacks
  declared via consts (`IMPLEMENTS_DESTRUCTOR`, `IMPLEMENTS_DOWN`):
  `destructor(self, env)` runs before free (plain `Drop` also always runs and
  suffices unless the cleanup needs an env, e.g. to send), and
  `down(&self, env, pid, monitor)` fires when a process monitored via
  `ResourceArc::monitor` dies.
- `ResourceArc<T>` is an `Arc`-like handle over BEAM-refcounted storage
  (`enif_alloc_resource` / `enif_keep_resource` / `enif_release_resource`);
  Erlang holds the same resource as an opaque term, and `Encoder`/`Decoder`
  convert between the two. `make_binary` exposes resource-owned bytes as a
  term binary aliasing the allocation.
- Types register at load time against a NIF env, keyed by `TypeId`.

DREAM now owns a distinct immutable compatibility allocation in
`dreamvm-resources`; it does not reuse the mutex/close-oriented native
`Resource<T>`. `ResourceArc<T>` and every encoded magic-reference term retain
the same allocation through typed or erased Arc owners. One allocation-minted
reference supplies stable BEAM identity. Construction resolves the exact
registered type in the current normal loaded call; encoding requires the same
VM domain; decoding requires the exact generation, selected name, and Rust
type. Owned decode reconstructs a typed Arc, while borrowed decode is anchored
in the call-rooted term payload. Old allocations may be re-encoded in a later
generation of the same VM but cannot be decoded as that generation's new type.
Custom destructors and ordinary Rust `Drop` run once, in that order, as
scheduler auxiliary work after the final mixed owner.

The three-leg ported-NIF corpus checks `new`/`From`, clone/echo identity, owned
and borrowed reads, interior mutation, reference classification, wrong and
unregistered types, and a term sent to another local process. A separate
stock/shim result checks that final-owner release runs the custom destructor on
a scheduler and that its no-caller Env can create a reference, decode portable
ETF, query local liveness/name registration, and send locally. Focused tests
cover ordinary/unrelated/legacy negative terms, nested scope restoration,
same-domain replacement versus foreign-VM behavior, borrow lifetime escape,
exact-generation callback allocation gates, per-VM queues, shutdown fallback,
panic containment, deterministic final Drop, live/dead/same-target monitor
identity, repeated and cross-resource/VM demonitoring, purge, self-held final
release ordering, sibling live-set exit routing, and demonitor/exit/destructor
races. The public learning path is
[Using Rustler resources](../reference/rust-sdk/rustler-resources.md).

What forces the design pass:

- **Transactional registration and load (landed).** Rustler's generated
  `init!` registers the module's collected resource types before invoking its
  optional load callback. DREAM filters link inventory by the exact `init!`
  module and native owner, so one statically linked crate cannot register
  another crate's types. Each VM/module-generation load attempt stages resource
  types and loaded-generation state, invokes the callback exactly once outside
  the code-server lock with an initialization-kind `Env`, exact load info, the
  real load caller's bounded process/VM capability, and the live caller
  timeslice capability, then commits on `true`. Registration
  failure, `false`, or panic rolls back; exact stale attempt tokens are rejected
  and an aborted state may be retried without mutating an earlier generation.
  Exact repeated type/name registration is idempotent, while a different type
  claiming the name and the 1,024-type cap fail loudly. Callback side effects
  are ordinary host effects and cannot be rolled back. This follows the
  candidate-token discipline in
  [ADR 0034](../decisions/0034-scheduler-owned-code-load-transactions.md) and
  the [code-server scope](../crates/dreamvm-code-server.md). It also permits a
  zero-function resource-only and callback-only `init!` without making a bare
  empty registration succeed. The immutable published registration set is
  coordination metadata, not the allocation or callback-vtable design.
- **Allocation during initialization is rejected (source-verified).**
  Rustler 0.37.4's `ResourceArc::new` unconditionally reaches
  `enif_alloc_resource` (`rustler/src/resource/arc.rs`). OTP's implementation
  has an internal checked-build assertion that the resource type already has
  committed owner links and labels this requirement "not allowed in
  load/upgrade" (`erts/emulator/beam/erl_nif.c::enif_alloc_resource`). Upstream
  defines no supported result, and Rustler 0.37 exposes no upgrade callback.
  DREAM therefore gives its load callback no allocation authority and masks
  any authority inherited through re-entrant normal-call code. It also marks a
  sticky initialization violation before panicking, so callback code cannot
  catch the panic and commit anyway. The candidate load is vetoed, its payload
  drops once, and the registration transaction remains unpublished. A later
  independent shim registration proves the sticky scope was cleared;
  `aborted_resource_registration_does_not_leak_a_searchable_type` in the code
  server lifecycle tests owns the same-VM abort/retry proof. This path must not
  be run as a stock-runtime differential oracle because upstream behavior is
  undefined and assertion-protected.
- **Lifecycle mapping.** Custom `destructor` and ordinary `Drop` now run as
  bounded scheduler auxiliary work after final mixed-owner release. The fresh
  destructor Env has no caller or timeslice but exposes references, portable
  ETF, local liveness/name lookup, and no-sender local send. Callback panic is
  contained before ordinary Drop. Process-down declarations use the same exact
  generation and fresh no-caller callback profile. Rustler monitor tokens are
  per `ResourceArc::monitor` call: one resource may monitor multiple arbitrary
  target PIDs, each may be independently demonitored, and target death calls
  `down` without closing or destroying the resource. The VM domain holds weak
  active registrations and pre-reserved scheduler jobs. Exit must acquire a
  strong borrowed callback job before final allocation drop begins; once it
  does, destruction cannot pass the callback. If destruction wins, it silently
  removes the monitor. This is a separate per-resource monitor mechanism and is
  not mapped onto DREAM's single-owner cleanup-before-close hook.
- **Identity across copies (landed for normal calls).** A resource term sent
  between processes keeps the same allocation and stable reference identity;
  the payload drops once after the final Rust or BEAM owner.
- **Resource binaries (landed).** Safe `make_binary` roots a named binary lease
  and its closed resource-allocation manifest behind the selected byte window.
  The selector uses
  `for<'a> FnOnce(&'a T) -> &'a [u8]`, strengthening Rustler 0.37.4's weak
  published lifetime so unrelated captured storage cannot enter the binary.
  A retained binary decodes as the exact resource type and generation. Derived
  views through 512 bits, `binary:copy`, ETF, and distribution materialization
  keep the byte value but lose resource identity; larger and nested large views
  retain it. Normal and dirty calls require exact generation authority. A load
  callback may expose an already-owned same-VM resource but gains neither
  allocation nor general decode authority. Selector panic is contained and
  resumes as one `nif_panicked`; final mixed ownership drops once. The unchecked
  helper remains absent under DREAM's safe-Rust policy.

Resources are required completion work. This is an amendment to the earlier
common-profile scope, not an exception to ADR 0025: that ADR's point 1 already
places resources in the Rust-native spine.

Value: high. Resources are the second pillar of real Rustler usage (any
crate holding native state: database handles, tokenizers, parsers), and the
largest population of crates the shim cannot currently compile.

## 8. `OwnedEnv` and arbitrary-thread send

State: **permanently declined** for the exact Rustler API and ownership
semantics.

Rustler's `OwnedEnv` (`rustler/src/env.rs:204-350`) is a process-independent
term workspace:
`OwnedEnv::new().run(|env| ...)` builds terms outside any call,
`send_and_clear(pid, f)` sends from a non-VM thread (and *panics* on a
VM-managed thread), and `save`/`SavedTerm` moves a term across `run` calls and
threads with generation checks. The dominant real-world use is a worker thread
streaming progress messages back to a BEAM process.

ADR 0025 names exactly this process-independent environment and
arbitrary-thread send assumption as a semantic boundary DREAM does not
reproduce. Rustler assumes one global VM per OS process; a bare
`OwnedEnv::new()` carries no VM handle. DREAM supports multiple `Vm`s per
process and requires explicit ownership, so introducing process-global "the
VM" state is declined rather than retained as an implementation design gate.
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
matrix must pin the compile-time rejection and this recipe.

## 9. The C `erl_nif` ABI

State: **permanently declined** (ADR 0025, decision point 2: "permanently out
of scope").

DREAM loads no shared objects. The shim's entire premise is the opposite
mechanism: the NIF functions are `#[bif]`s compiled into the executable, and
the module-keyed interception answers `load_nif` precisely *because* there is
no `.so` and nothing to version-range against an external ABI. Binary
`erl_nif` compatibility would require an Eterm-emulation arena and ~90
`enif_*` shims coupled to term-representation internals (ADR 0025's rejected
alternative A), serving a population the curated re-authoring strategy and
this shim already address at the source level. ADR 0025 point 3 keeps one
bounded escape hatch: a *curated* `.so` shim behind its own future ADR, only
if a concrete consumer arrives whose NIF demonstrably cannot be re-authored.
Nothing in the Rustler-shim track changes that calculus, because a Rustler
crate by definition has Rust source.

## Suggested sequencing

The dependency structure is: section 5's call arena, Rustler-local value layer,
and generated normal-NIF conversion seam have landed. Ordinary codec/helper
families, derives, feature codecs, and normal/dirty resource values/codecs have
also landed. The exact-generation linked-function, resource-registration,
load-callback lifecycle, scheduler-owned custom destructor execution,
resource monitoring/down callbacks, safe resource binaries, and one realistic
stateful-resource composition have landed. Hash-validated `LOCAL_EXT` and weak
resource recovery through direct ETF, textual references, and generic
distribution re-encoding have also landed on ADR 0040's exact VM identity. An
unchanged pinned-OTP/DREAM BEAM probe now certifies same-runtime local
round-trip, compression, corrupt-hash rejection, and the deterministic-option
conflict. The terminal operation matrix and aggregate identity-ordering replay
are active. Unsupported upstream load/upgrade allocation is source-verified;
DREAM safely vetoes its load callback.
`OwnedEnv` is a certification and migration item, not an implementation step.

1. **Immediate correctness and census (landed):** dirty scheduling composes
   with the fallible-return fold, the public macro grammar rejects unsupported
   options instead of swallowing them, and the Rustler 0.37.4 matrix and
   same-source oracle cover the resulting behavior.
2. **The safe call arena and semantic codec layer (landed)** (section 5): the bounded
   public `Term<'call>` handle, `Env` lowering, lifetime-independent promotion,
   exact traits, value families, generated normal-NIF argument/return
   conversion, all `Error` outcomes, aliases, `Return`, `OwnedBinary`, and the
   unified panic boundary, ordinary codec/helper families, inspection, and
   safe binary surface are proven. Lifetime-generic `in_env` and its checked
   same-callback boundary are proven; independently owned environments remain
   with the permanent `OwnedEnv` decline.
3. **Derives (landed)** (section 6): all five product derives and all three
   enum derives compile through the shim, with their exact shapes and edge
   behavior in the three-leg oracle.
4. **Resource values after transactional registration (landed)** (section 7): exact
   erased identity and the normal/dirty value/codec lifecycle have landed over
   the per-generation transaction, followed by custom destructor execution,
   monitor/down, safe binaries, a stateful lifecycle proof, and weak local ETF
   recovery without weakening resource identity. Preserve DREAM's explicit
   load-callback veto for upstream-undefined initialization allocation.
5. **Certification:** every matrix row reaches a terminal classification.
   Compile-reject the `OwnedEnv` family with the section 8 migration, and keep
   the same-source stock-BEAM/DREAM oracle as the support proof.

The C ABI stays where ADR 0025 put it.
