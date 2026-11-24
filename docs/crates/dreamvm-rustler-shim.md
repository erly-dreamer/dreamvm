# dreamvm-rustler-shim (package `rustler`) + dreamvm-rustler-macros

Layer: exempt (compile-time compatibility shim, package name `rustler`; see ADR 0001 and `layer_excluded_crates`)

## Current activation boundary

Linked callbacks use the selected module-load and normal/dirty invocation
owners. The external `linked-rustler` consumer loads a real wrapper through
`code:load_binary` and `on_load` using the public VM builder. It covers return,
exception, panic containment, dirty CPU/I/O resource identity, reload rejection,
and independent VM activation. Local NIF markers execute their original BEAM
fallback until that exact generation owns loaded resources. External calls
select committed current code; local markers retain their own generation.

The unchanged ported-NIF source and Elixir wrapper also execute the value,
resource-lifecycle and custom-tracer oracle expressions on the assembled
runtime, with complete output agreement against stock Rustler 0.37.4. Pinned
host Mix compiles the example's BEAM modules; DREAM executes them and their
linked callbacks. `cargo xtask check-rustler-oracle` runs the stock BEAM
oracle in `preflight`, while `cargo xtask check-rustler-oracle --dream-executable <path>`
runs the full stock-vs-assembled-DREAM differential against the built runtime.
The linked consumer qualifies caller-death completion,
retained-generation resource binaries, final-owner destruction, and failed
load-callback rollback with successful retry. The
[compatibility ledger](../plans/rustler-shim-ledger.md) records the supported
source profile, and the
[public native-function reference](../reference/rust-sdk/native-functions.md)
describes the reproducible assembly and comparison workflow. Changed runtime
acceptance still requires fresh ordinary assembly and integrated checks.

Rustler 0.37.4's call-scoped `Env` does not select owned BEAM calls.
`ProcessBifContext::apply` and `apply_fun` belong to the separate DREAM-native
callback API. Rustler callbacks retain their upstream lexical return
contract; this compatibility profile adds no reentry method to `Env`.

Map snapshots and point lookup consume the source document's hidden sequential
pair-attempt iterator in original wire order. Snapshot collection still refuses
on the first malformed pair, while point lookup keeps its original skip/continue
behavior. Snapshot/arena retention and first-match lookup behavior are unchanged;
an early match does not project later pairs.
The owning BIF-traits sibling-cursor decision controls bounded traversal without
a feature forwarded by this facade. Generic document-codec random projections
remain separate and unchanged.

## Purpose

A `rustler`-named drop-in compatibility shim so an **unmodified** high-level
Rustler 0.37.4 NIF crate compiles and runs on DREAM within the supported
profile below. The supported identity/ETF profile and permanent semantic
boundaries are named explicitly. A DREAM build injects a Cargo
`[patch.crates-io] rustler = { path = <this crate> }`, redirecting a crate that
depends on `rustler` to the shim. The same native source then runs on stock
BEAM (real `rustler`) and on DREAM (this shim): the dual-run adoption path for
performance-NIF authors (run the suite against DREAM for its clustering/clock
superpowers while keeping BEAM in production).

The package name is literally `rustler` because Cargo `[patch]` cannot rename
the crate it replaces, and `use rustler::...` in the unmodified source must
resolve. It is therefore an external compatibility crate, exempt from the
`dreamvm-` prefix convention (ADR 0006) and from the layer map, exactly like the
other compat/proc-macro crates. It is a workspace member so the gate builds and
lints it; the source bundle auto-includes it for the `[patch]` target.

The crate uses the canonical lexical call arena without a migration selector.
It retains Rustler's `nif_version_2_15` default marker. Its dependencies use
the same heap and ownership authority as runtime callers.

## Supported source version

The selected high-level source profile remains Rustler 0.37.4. The unchanged
linked consumer also passes its common normal/dirty, resource and
retained-generation controls on stock Rustler 0.38.0. Those shared APIs do not
qualify 0.38's new surface or select a package upgrade.

The [0.38 changelog](https://rustler.hexdocs.pm/changelog.html#0-38-0-2026-05-25)
and [exact source](https://docs.rs/crate/rustler/0.38.0/source/src/) identify the
concrete differences a future unchanged-source consumer must exercise:

- `Term::size` adds NIF 2.18 selection and OTP 29 term-size semantics.
- UTF-8 and existing-atom constructors depend on NIF-version selection.
  Deprecated `try_from_bytes` and `try_from_str` change a missing atom from
  `Ok(None)` to `Err(BadArg)`.
- `NewBinary::from_iter` and binary Serde sequence decoding add construction
  and conversion behavior.
- Codegen removes the deprecated explicit function array in `init!`. New raw
  resource-pointer access remains outside the high-level C-ABI boundary.

An upgrade requires a concrete consumer, exact source comparison,
unchanged-source stock/DREAM oracles, and resource/VM/generation assessment.
Change the package identity, feature graph, generated entry, supported ledger
rows, public guidance and corpus anchor together after that qualification.
NIF-version build mismatches remain separate from DREAM runtime failures.
Current-runtime qualification of 0.37.4 does not require selecting 0.38.

## Shape

Two crates, one substrate:

- `dreamvm-rustler-macros` (proc-macro): `#[nif]` lowers a Rustler NIF to a
  DREAM `#[bif]` (module from the crate-root const; name/arity derived; fixed
  Rustler-compatible cost provenance described below);
  `init!` binds the BEAM module once via a crate-root `__DREAM_RUSTLER_MODULE`
  const *and* registers a module-keyed `ModuleNifInterception` (below) so the
  wrapper's `-on_load` commits. This works because a Rustler crate is one module
  per crate. It also derives Rustler's five product codecs and three enum
  codecs: maps, tuples, records, Elixir structs and exceptions, unit enums,
  tagged enums, and untagged newtype enums. ADR 0003 keeps `#[bif]` as *the*
  BIF surface: these macros are a pre-processor emitting ordinary `#[bif]`
  and codec impls, wearing Rustler's names.
- `rustler` (this facade): re-exports macros and call-scoped codec types. Its
  hidden `__private` module exposes the lexical registration, dispatch, load,
  and resource callback capabilities needed by generated code. Call terms name
  immutable canonical semantic documents in one branded arena. Owning VM terms,
  raw environment operations, and inverse dirty dispatch are absent. Ordinary,
  dirty, load, and resource callbacks use the same document helpers for lists,
  maps, tuples, scalar codecs, and resource edges. Detached dirty arguments keep
  their existing canonical carrier; no call handle escapes its arena.

Serialization and portable term hashing traverse the immutable document using
the canonical ETF encoder and portable hash stream. Checked subbinary
construction retains the actual input binary backing through document capture
and destination encoding. Results through 64 bytes copy at installation;
larger and unaligned windows preserve the original retained allocation.

`init!` accepts Rustler 0.37.4's module string and its optional function-list
argument, reproducing Rustler's deprecation warning before ignoring that list.
It accepts the first `load = callback` option and rejects unknown assignments,
malformed tails, and non-string modules with compile-time diagnostics. Before
the optional callback runs, the shim registers the module's collected
`#[resource_impl]` declarations in the same per-VM, per-module-generation load
transaction. The transaction commits when automatic registration succeeds and
the callback returns `true`; automatic-registration failure, callback `false`,
or callback panic rolls it back.

Automatic `#[resource_impl]` declarations and manual `Env::register::<T>()`
share one descriptor constructor. It propagates the final
`IMPLEMENTS_DESTRUCTOR` and `IMPLEMENTS_DOWN` constants, including an explicit
`false` override of a method, plus compile-time `Resource::TYPE_NAME` and
`Resource::LAYOUT_HASH` (ADR 0066). Under `CodeServer::is_dev_reload_enabled()`,
`AttachedCoreRustlerVm::on_module_load` permits idempotent `.beam` reloads of
NIF wrapper modules, preserves `ResourceArc<T>` type instances when
`LAYOUT_HASH` matches across `dylib_gen`, and raises
`{stale_dev_resource, TypeName, OldGen, NewGen}` when a struct's layout changes;
standard and `--release` runs keep OTP's `{error, {upgrade, ...}}` rejection.
Destructors and process-down callbacks are staged
for scheduler-owned execution. Ordinary Rust `Drop` uses the same auxiliary
lane.

Each destructor and `down` callback receives a fresh no-caller `Env` with one
immutable semantic document arena. The callback profile supports atoms, booleans,
integers, finite floats, unit and typed tuples, UTF-8 strings, whole binaries,
local pids, references, decoded ETF subtrees, dynamic predicates, semantic
comparison and Rust hashing, resource references, and resource-backed
binaries. It also supports vector/list codecs, list iteration and cell
inspection, selected map documents, and same-VM local-pid lookup, liveness,
and delivery. Tuple helpers and internal hashing use that same document.
`Term::to_binary`, portable term hashing, and checked subbinary construction
use that same document without creating a second term authority.
The callback has no caller identity or timeslice authority.
Typed resource decoding checks the exact registered lease for both a selected
magic reference and a selected resource-backed binary. References projected from resident arguments recover their payload through
only the current call's exact VM identity domain. The recovered payload is
rooted in the existing call arena before a borrowed decoder lends it. Original
detached argument owners remain retained through worker execution and result
installation, including caller cancellation, because the VM recovery directory
holds weak resource associations.

The selected normal and dirty NIF call arena roots each Rustler `Term` in one
call brand, runs the body once, and returns a single-register `BifRet<'call>`
or detached dirty outcome. Synchronous normal-scheduler calls execute directly
over `NifCallCtx<'ctx, 'call, 'vm>` (`&'ctx mut BifCtx<'call>`, `&'vm AtomTable`,
`&'vm SharedColdResourceTable`, and optional `&'vm EtsRegistry`) via
`run_core_nif_on_ctx` without intermediate `DetachedTermSlab` staging on
arguments, return values, `Term::list_prepend`, `Term::to_binary`, or
`num_bigint::BigInt`. Explicit `badarg` and caught body panics remain distinct
terminals. The process capability supplies atom, reference, ETF, and send
effects; the timeslice capability supplies the call's reduction decision.

## Module-keyed load_nif interception (a trust-boundary path)

Stock BEAM runs a Rustler crate by loading its `.so`; the wrapper's `-on_load`
calls `erlang:load_nif(Basename, _)` and commits only when it returns `ok`.
DREAM loads no `.so` (the functions are `#[bif]`s compiled into the build),
so it must answer that `load_nif` some other way. The curated OTP-NIF
replacements register a basename-keyed `NifInterception` that lists every
`*_BIF` and is answered by `.so` basename. The shim cannot: `init!("Mod")`
supplies neither a basename (nothing loads) nor a function list.

So `init!` registers a `ModuleNifInterception` keyed purely on the module. At
`load_nif` time, when no basename interception matches, DREAM keys on the exact
module generation executing the direct call and begins an attempt only when
that declaration's native crate owns at least one linked `#[bif]`, automatic
resource declaration, or load callback under the same module. This is a deliberate trust
decision, recorded in `docs/stewardship/trust-model.md`: faking module `M`'s
load is sound because `M`'s functions are the developer's own code compiled into
this executable and confirmed present, not an untrusted `.so`; there is no
external `.so` ABI to version-check and the fake is
narrowly triggered. Loaded state belongs to each VM's code server and follows
the pending/current/old generation through commit, abort, delete, rollback, and
purge. Resource registration and the callback execute outside the code-server
lock, then an exact attempt token finalizes the generation; stale finalization
is rejected. A repeated call reports OTP's `reload`; replacement reports `upgrade`
because Rustler 0.37.4 supplies no upgrade callback; old code reports `old_code`;
and `apply/3` reports `bad_lib`. Resource-only and callback-only declarations
are valid; a bare empty `init!` still fails the load. The basename-keyed
path and its verified versions are untouched.

Link-time registration is not dispatch authority. The canonical VM builder
marks only Rustler-authored functions owned by the `init!` declaration's exact
native crate and module; DREAM-native functions in that crate remain
independent. Local NIF interception, ordinary MFA dispatch, and synchronous
external-fun re-entry verify activation before they decode arguments or enter
the body. A true local interception uses its exact current or retained-old
generation. Fully-qualified MFAs and named external funs always use committed
current code, even when old same-module code initiated the call. One owned
registry snapshot supplies both admission and body authority. Vetoed loads,
unactivated replacements, same-named foreign module objects, and same-named
modules in another in-process VM raise OTP-shaped `nif_not_loaded` rather than
borrowing an active generation.

## Type surface

Shipped (the common performance-NIF profile the ported NIFs use):

- `Binary<'a>`: a call-scoped byte view plus its rooted source term. Direct
  binary decoding borrows the term backing. Iodata decoding roots flattened
  bytes as a new binary term for `to_term`, `From<Binary> for Term`, and
  encoding, matching Rustler 0.37.4. It dereferences to `[u8]` and supports the safe
  conversion, ownership, equality, hash, and borrow helpers. Complete binary
  inspection and resource-backed binaries use the same immutable document
  authority. Checked subbinary construction validates its byte range and
  follows OTP's small-copy and retained-backing rules; the unsafe unchecked
  helper is absent.
- `OwnedBinary`: an owned mutable BEAM binary with the safe Rustler
  allocation, resize, conversion, release, collection, borrow, equality, and
  hash surface. Raw construction is declined; unchecked subbinary construction
  is absent under the safe-Rust policy.
- `NewBinary<'call>`: a mutable builder tied to one normal or dirty NIF
  call. Source fills its slice and consumes it into `Binary<'call>` or
  `Term<'call>`; DREAM
  freezes and roots immutable bytes only at that conversion boundary. A
  zero-length builder is valid. DREAM safely zero-initializes new storage and
  currently copies completed nonempty bytes into the immutable term
  representation, so portable source must initialize bytes and must not rely
  on zero-copy or ERTS small-binary placement.
- `Term<'call>`: a public `Copy`, invariant handle into one safe normal-call,
  dirty-worker, initialization-callback, or resource-callback arena, not a
  re-export of DREAM's owning term. `get_env`, lifetime-generic same-arena
  `in_env`, `TermType` inspection, and predicates are supported across those
  arenas. Safe list, tuple, map, binary, iodata, and dynamic helpers operate
  on immutable documents in every supported callback context. The generic
  destination lifetime matches Rustler 0.37.4 source used by reusable helpers. DREAM creates one
  environment per supported callback, so a distinct callback arena is rejected
  rather than rebound.
  Every generated NIF routes values through one process-aware `Env` dispatch
  path even when source omits `Env`; normal wrappers root source documents,
  while dirty wrappers move detached argv into the worker arena.
  Both decode through Rustler's traits, apply semantic return conversion, and
  move the selected root out after the brand ends. Direct,
  `NifResult<Term>`, alias, and `Return::Term` paths are checked.
  Independently owned environments and application-created thread-transfer term
  shapes remain rejected with the permanently declined handleless `OwnedEnv`
  family.
  `Term::to_binary` encodes through the selected document codec, and portable
  `hash_phash2` uses the BEAM hash traversal. `hash_internal` uses document
  semantics and remains an implementation hash; do not persist it or compare
  it with ERTS hashes. Rust's `Hash` writes `hash_internal(0)` as one `u32` to
  the supplied hasher, matching Rustler's source contract. Decoded ETF subtrees can be
  inspected and resent as the same BEAM value. `Debug` is a DREAM diagnostic.
  Ordering exact-tiebreaks integer `1` and float `1.0`, preserving Rust's
  `Eq`/`Ord` contract. Magic references report `is_ref() == true` and
  `TermType::Ref`; that category alone does not grant typed resource decoding.
- `Atom` and the `atoms!` macro. `Atom` wraps the env-free
  `erly_symbols::Atom`; the shim's call-scoped `Encoder`/`Decoder` admits an
  encoded canonical name through the current VM's atom table before rooting
  it, so atom-typed NIF arguments and returns flow without bypassing per-VM
  quotas. Env-free accessors remain reusable across VMs; each VM admits the
  name independently on encoding. `atoms!` mirrors
  Rustler's shared-cell + accessor shape but interns env-free (no `OwnedEnv`).
  Its arbitrary string expressions are evaluated once in declaration order;
  the shared initializer enforces Rustler's Latin-1/255-codepoint contract and
  retries after a panic. Built-in accessors and the document-backed
  `is_truthy` helper live under `types::atom`. Only `false` and the `nil` atom
  are falsey; the empty list is truthy. `Atom == Term` is supported in Rustler's
  one direction, and the reverse comparison is deliberately a compile error.
  Fidelity gap: Rustler's `Atom` is `Copy` (a term handle), DREAM's is an
  `Arc<str>`, so the shim's is `Clone`: the `atoms!` common case (an accessor
  per use site) is unaffected. Ordinary process calls support `to_term`,
  `from_term`, Latin-1 `from_str` / `from_bytes` / `try_from_bytes`, and
  `Term::atom_to_string`. The document-backed
  `types::elixir_struct::{make_ex_struct, get_ex_struct_name}` helpers construct
  and inspect the conventional `__struct__` marker with exact `BadArg` behavior.
  Creation and existing-only lookup route through the
  live VM atom table; more than 255 Latin-1 codepoints is `BadArg`, absence is
  `Ok(None)`, and table-capacity failure raises `system_limit`. The macro uses
  a doc-hidden env-free helper in its generated ABI; application source uses
  upstream's `atoms!`, `Atom::{from_str,from_bytes,try_from_bytes}`, and
  `Term::atom_to_string` surface rather than a DREAM-only constructor or text
  accessor.
- `Error`, `NifResult`, and `Return<'call>`: normal NIFs and dirty codecs
  match Rustler's semantic `NifReturnable` outcomes. `BadArg` raises `error:badarg`; `Atom`
  returns the named atom; `RaiseAtom` raises it; `RaiseTerm(Box<dyn Encoder>)`
  raises the encoded payload; and `Term(Box<dyn Encoder>)` returns
  `{error, payload}`. `Return::{Term,Error}`, aliases, and the `OwnedBinary`
  special return use the same live Env. Rustler's Latin-1 atom conversion and
  255-character boundary are preserved. Decode, body, encode, invalid error
  atom, and completion panics all raise exact `nif_panicked`.
- Rustler's exact env-threaded `Encoder` and `Decoder<'a>` traits, plus
  `Term::decode`, are available for direct call-scoped use. The shim-local
  value layer covers `Term`, references, sized boxes, all integer widths,
  `bool`, `f32`/`f64`, UTF-8 strings, vectors/slices, unit and tuples through
  arity seven, `Option` (`nil`), tagged `Result`, `HashMap`, inclusive ranges,
  `Path`/`PathBuf`, `Truthy`, `ErlOption` (`undefined`), `Atom`, `Binary`,
  `LocalPid`, and environment-scoped `Reference<'call>`, plus `BigInt` when
  `big_integer` is enabled. It intentionally preserves
  Rustler-specific edges: narrow integers decode
  through the upstream wider width before casting, `f64` accepts only
  integer terms representable as `i64`, `f32` rejects non-finite narrowing,
  and an improper list panics at Rustler's NIF panic boundary. Generated normal
  `#[nif]` argument and return conversion consumes these traits directly, so a
  bespoke application codec works without return-type spelling heuristics.
  The selected resource-callback subset is the semantic-document profile named
  above. Vector encoding uses a flat shared list spine so large vectors do not
  create a recursive document drop chain.
- Product-shape derives: `NifMap`, `NifTuple`, `NifRecord`, `NifStruct`, and
  `NifException`, re-exported from the `rustler` root as upstream does.
  Named/unit maps use atom keys; tuple and record derives also support tuple
  structs; Elixir struct/exception derives require named fields or a unit
  struct. `#[rustler(encode)]` and `#[rustler(decode)]` select one direction,
  and generic/lifetime bounds follow Rustler 0.37.4's templates. Exceptions add
  `__exception__: true` when encoded but, like upstream, decoding checks the
  `__struct__` module and data fields rather than requiring that marker.
  Unknown or malformed derive options are deliberately rejected instead of
  reproducing upstream's swallowed-parser-error bug.
- Enum derives: `NifUnitEnum` maps unit variants to snake-case atoms;
  `NifTaggedEnum` maps unit variants to atoms, tuple variants to tagged
  tuples, and named variants to `{tag, map}`; `NifUntaggedEnum` encodes only
  its inner newtype value. Untagged decoding tries variants in declaration
  order and keeps the first decoder that succeeds, including when more than
  one variant could accept the term. Direction selection and generic/lifetime
  bounds follow Rustler 0.37.4, and invalid declarations receive stable
  diagnostics rather than macro panics.
- Leaf types and helpers (roadmap 4): `BigInt`; `LocalPid`;
  `Reference<'call>` with the exact `Copy` term-wrapper, deref, conversion,
  codec, `in_env`, and ordinary, dirty, load-callback, and resource-callback
  `Env::make_ref` surface;
  the safe binary/owned-binary/NewBinary surface; `TermType` and term
  predicates; list iteration/construction/length/cell/reverse/prepend; tuple
  get/make; exact map construction/get/size/put/remove/update; double-ended
  `MapIterator`; and binary/iodata conversion. These list, map, raw tuple,
  struct, and iodata helpers retain their full default-backend contract. They
  are only partly in the selected resource-callback semantic-document subset:
  empty-list construction and list iteration, length, and cell inspection are
  available, while prepend, reverse, raw map, tuple, and iodata helpers are not.
  Map constructors reject duplicate exact BEAM keys. A `HashMap<K, V>` decoder
  can still be lossy when distinct BEAM keys decode to the same custom Rust
  key; the last visited value wins, and map visitation order is not portable.
  `MapIterator` preserves one stable forward/reverse order within an instance,
  but neither OTP nor DREAM promises the same order across runtimes. DREAM
  eagerly snapshots its pairs, making construction O(map size) in time and
  storage.
- Safe public topology: the root `env`, `error`, `return`, `schedule`,
  `dynamic`, and `types` paths exist for the shipped high-level items. The
  ordinary `types` aliases include `Atom`, `Binary`, `Decoder`, `Encoder`,
  `ErlOption`, `ListIterator`, `LocalPid`, `MapIterator`, `NewBinary`,
  `OwnedBinary`, and `Reference<'call>`; feature-enabled builds also expose
  `types::BigInt`, which converts values outside `i128`/`u128` through the
  ETF big-integer form that OTP's `term_to_binary/1` writes. Codec implementation paths such as `types::i128`,
  `types::primitive`, and `types::string` are present without inventing raw-C
  behavior. The safe Cargo graph matches Rustler 0.37.4: defaults chain through
  `nif_version_2_15` to `nif_version_2_14`; `2_17` chains through `2_16` and
  `2_15`; `big_integer` and `serde` enable their optional dependencies; and
  the empty historical `derive` spelling is accepted. The feature-gated
  `rustler::serde` module and root `SerdeTerm` implement Rustler 0.37.4's
  complete high-level conversion table for normal and dirty calls, including
  borrowed strings/bytes, bulk map and struct construction over stack-inline
  buffers (up to 32 entries), stack-inline sequence and tuple construction (up
  to 16 elements) with zero-copy tuple deserialization, borrowed `&str` atom
  deserialization from the atom table without per-field `String` allocations,
  detailed errors, and exact wrapper panic behavior.
  Dirty `SerdeTerm` uses the worker arena and its borrowed exact-VM atom
  capability for atom-bearing shapes. Direct initialization conversion uses
  the load caller's bounded exact-VM atom capability, so atom-bearing shapes
  work there too.
  The generated ABI uses the ordinary process-owned call arena and canonical
  term stack. External Rustler crates select only their source-compatibility
  features.
  The version spellings are compatibility/minimum markers, not selectors for
  an ERTS C ABI. `Term::get_erl_type` remains
  deliberately absent because it returns `sys::ErlNifTermType` from the
  permanently declined C ABI; use `Term::get_type` and `TermType` instead. A
  compile-fail proof keeps that migration visible. The raw-ERTS `allocator` feature is
  intentionally absent, so Cargo rejects it rather than silently accepting an
  empty approximation.
- Scheduling: `#[nif(schedule = "Normal" | "DirtyCpu" | "DirtyIo")]` maps
  the dirty classes to DREAM's `dirty_cpu`/`dirty_io` and leaves `Normal` on
  the scheduler. An unmodified Rustler dirty body has no token
  parameter; DREAM's dirty `#[bif]` contract requires a trailing
  `token: CancelToken`, so the `#[nif]` lowering synthesizes and ignores it.
  Ignoring the token reproduces stock-BEAM run-to-completion (a dirty NIF is not
  cancellable), so the dual run holds; native `#[bif]`s keep their own
  cancellation lever. Unlike stock BEAM which queues dirty NIF calls without an
  admission cap, dispatch admission is bounded by `BlockingPoolAccounting` (`pool_size + 64`
  on Tokio, `4 + 64` on fallback pool) and raises catchable `error:system_limit` on
  saturation per `docs/stewardship/resilience.md`. A dirty NIF passed as a `lists`, `maps`, or ETS
  higher-order callback keeps this handoff: the interpreter stages its
  registry handle, dispatches the body exactly once, and resumes the outer
  operation after the trap completes. The same-source oracle proves this with
  `maps:update_with/3` calling an atom-returning DirtyIo Rustler NIF. A Normal
  Rustler callback remains on the caller's scheduler, but its process-aware
  registration enters through the loaded BEAM wrapper and the bytecode
  apply-fun staging path. Resolved static DREAM-native callbacks are also
  staged uniformly, even when synchronous, so every native outcome has one
  safe continuation path. Repeated `name` /
  `schedule` options use Rustler's
  last-value-wins behavior. The scheduler detaches argv, the worker rehydrates
  one branded arena for Rustler `Decoder`/body/`NifReturnable`, and the result
  or exception is detached before handoff back. Marked Rustler dirty dispatch
  captures the selected VM, and the worker borrows a call-bounded view with
  only atom admission/existing lookup, reference minting, and portable ETF
  decoding. This supports call-scoped `Term`, `Binary`, `Reference`,
  borrowed/application codecs, recursive `Atom`, atom-bearing serde, all
  semantic `Error` variants, and `Env::make_ref` without bypassing the selected
  VM's atom quota. Resource values use a separate exact-generation capability;
  process reads and sends likewise remain distinct from both VM and resource
  access. After resolving overrides, the actual
  exported NIF name (or the Rust function identifier by default) must contain
  only non-control ASCII, matching Rustler 0.37.4. Retrofitting cancellation into
  an unmodified body stays a non-goal (below).
  `SchedulerFlags` is available both at the crate root and under `schedule`,
  with exact upstream values `Normal = 0`, `DirtyCpu = 1`, and `DirtyIo = 2`.
- Scheduler context: `thread::is_scheduler_thread()` is supported independently
  of Rustler's declined worker-spawn family. It returns true inside normal NIF
  bodies, dirty CPU/I/O worker bodies, the optional module-load callback, and
  resource destructor/down callbacks, and false on unmanaged host threads or
  direct off-slot shim calls. The marker
  is installed only around Rustler dispatch, nests safely, and unwinds through
  an RAII guard; DREAM does not add a scheduler-loop flag or infer dirty VM
  capabilities from it. Resource destructor and `down` callback contexts both
  install the scheduler marker around their fresh no-caller environments.
- `Env<'call>` for bounded scheduling and call-scoped capabilities.
  `Env` must be the first
  Rust parameter and is excluded from BEAM arity; a later or second `Env` is a
  compile error, matching Rustler 0.37.4 codegen. A normal call carries a fresh,
  invariant-lifetime arena identity and capability over the live `EnvOps`.
  `Env::pid`, `Env::is_process_alive`, `LocalPid::is_alive`, local-only pid
  decoding, `Env::error_tuple`, and the atom operations above use that process
  capability. An admitted dirty call receives the caller pid and exact
  local-pid domain, while liveness and registered-name reads cross a narrow
  synchronous scheduler-query channel; it never receives `EnvOps` or a process
  authority borrow. Ordinary `Env::make_ref` rides the `EnvOps` route for a narrower
  VM-level service; initialization receives one object-safe, process-bound
  exact-VM capability, and a dirty call borrows the same narrow reference
  service from its admitted VM.
  All take the canonical node from the live ProcessState and draw from
  DREAM's node-wide counter shared with monitors and timers; the shim
  synthesizes neither. Ordinary Rustler references use OTP's three-word
  counter mapping, while `ResourceArc` references add OTP's magic marker
  without introducing a second counter. This is a current packing/parity
  guarantee built on ADR 0040's per-domain ownership and Internal/External
  provenance. Rustler requires an `Env` for reference creation, not a caller
  pid. Ordinary, admitted dirty, and initialization
  `Env::whereis_pid` reuse the
  existing node-global process registry, canonical-local-pid check, and live
  process observation. Direct local pids are returned without a liveness
  check; atoms resolve only live processes; missing/dead names, direct port
  terms, atoms registered to live local ports, and other shapes return `None`.
  Rustler's direct remote-pid path
  unwraps failed `LocalPid` decoding and therefore raises `nif_panicked`; the
  shim preserves and differentially checks that surprising edge.
  Normal, admitted dirty, initialization, and resource-callback
  `Env::send(&LocalPid, message)` encode in their respective call arenas and
  return the opaque `env::SendError` on a dead target, exiting sender, or
  foreign-VM retained pid. A normal or initialization send is the caller's
  signal, so it keeps order with the signals the caller's turn already queued
  (`dreamvm_core_bif::turn_signals`). A callback has no current sender. Its immutable
  semantic document remains intact
  until the destination scheduler admits, constructs, and publishes it;
  sealing, construction, admission, or publication refusal also returns the
  opaque error. Callback delivery carries the undefined message token and has
  no sender identity or sender-side send trace. Its local-pid-only runtime seam
  wakes resident and sibling targets and reports producer admission across the
  target-exit race. Process-call sends carry ERTS's `am_undefined` message token,
  emit ordinary process send tracing, and neither advance nor emit sequence
  tracing. The API does not accept names or inherit BEAM `!`'s
  success-on-dead rule.
  `LocalPid` retains a lightweight opaque VM-domain allocation, so colliding
  visible pid values from independent in-process DREAM VMs remain distinct for
  equality, hashing, ordering, liveness, encoding, and sending. Holding it
  retains no resident authority or registry. Within one domain its comparator
  follows OTP `enif_compare_pids`/`pid_common`: serial, process number, node
  atom, then creation. It is `Clone` rather than upstream's `Copy` because
  DREAM owns its canonical node atom and domain identity.
  `LocalPid::is_alive` borrows this representation even though upstream takes
  its `Copy` handle by value, preserving the common unchanged-source pattern
  that checks liveness and then passes the same pid to `Env::send`. Ordinary
  method-call syntax stays compatible. Direct by-value UFCS
  (`LocalPid::is_alive(pid, env)`) must become method syntax, and code that
  assigns `LocalPid::is_alive` to an explicitly by-value function pointer must
  use a small closure on DREAM.
  Dirty signatures may directly or recursively name `LocalPid`; worker decode
  and encode use the admitted VM's same domain. A retained value from another
  in-process VM is still rejected rather than being accepted from matching
  visible pid bits.
  For `schedule::consume_timeslice`, release OTP's
  `1..=100` clamp is applied, `40 * percent` reductions are charged, and the
  post-charge yield state is returned. A dirty call constructs a no-op
  timeslice capability inside its worker arena and returns `false`, matching
  `erl_nif.c::enif_consume_timeslice`. Nothing is stored in TLS or retained
  after the body returns. The documented term
  helpers consume this same arena. Initialization has a private arena and a
  narrow view of the real `load_nif/2` caller, matching OTP's `erts_pre_nif`
  setup. Caller/local-pid codecs and liveness, atom admission/existing lookup,
  `whereis_pid`, `error_tuple`, `make_ref`, portable ETF, and local-pid send
  work there without exposing `EnvOps`, resident authority, or an ambient VM.
  Destructors and `down` callbacks use a fresh process-independent arena with
  those exact-VM operations except caller identity/timeslice. Their resource
  allocation capability receives the exact VM domain separately from the
  opaque membership-only domain retained by `LocalPid`; the shim cannot widen
  a local-pid handle into identity authority. `Env::monitor` and
  `Env::demonitor` use that no-caller resource context without applying a
  caller-domain filter. Direct `ResourceArc::{monitor,demonitor}` calls from a
  destructor or `down` callback pass `None`, which is valid despite the
  callback's scheduler-thread marker. Arbitrary scheduler contexts still need
  `Some(env)`, while off-scheduler host calls pass `None`; exact resource, VM,
  process, and monitor identities remain enforced. Dirty `make_ref` and atom
  operations use D2-VM. Dirty
  `whereis_pid`, caller identity, and pid liveness use the query-only
  D2-process capability. Dirty `send` uses a distinct synchronous effect
  capability routed to the caller's scheduler. The worker detaches its encoded
  term before submission; the scheduler applies the same exact
  prepare/trace/commit executor as an ordinary call. Initialization send uses
  that executor directly through its active caller. Missing effect authority
  and foreign-VM pids reject before the message encoder, so an unsupported
  path cannot trigger encoder side effects.
  Rustler `Env::binary_to_term` and unsafe
  `Env::binary_to_term_trusted` are available in ordinary calls, dirty calls,
  the optional module-load callback, and resource destructor/down callbacks.
  Both decode one portable ETF prefix,
  return its exact consumed byte count, ignore trailing bytes, reject
  compressed tags at any nesting depth, and impose no default size or depth
  policy ceiling. ETF wire widths, checked lengths and available allocation
  still constrain decoding. A selected resource callback gets
  an immutable semantic document that its supported projections can inspect
  and `Env::send` can publish the same BEAM value. `Term::to_binary` serializes
  that document. Safe-mode active-export validation is
  iterative. BEAM-side callers that need a protocol-specific nesting bound
  can use `erlang:binary_to_term/2` with `{max_term_depth, N}`; Rustler's exact
  `Env` API has no limit option.
  The safe form
  admits no new atoms. For `EXPORT_EXT`, safe decoding reads the VM's monotonic
  active export-entry table, not callable-export liveness.
  Ordinary/trusted decoding stages valid MFAs in wire order; the next
  successful code-index commit promotes them. Imports are active before
  `on_load`, successful callbacks promote their own stubs, and failed
  callbacks leave those stubs staged for the next unrelated commit. Active
  entries survive delete and purge without making `function_exported/3` true.
  The
  trusted form may permanently admit atoms in decode order after the complete
  structural prefix validates. Admission stops at a semantic or atom-cap
  failure and otherwise survives a load veto or panic, while resource
  registration remains transactional. Dirty calls borrow the exact VM decoder
  only for the worker invocation. Uncompressed same-VM `LOCAL_EXT` validates
  its block hash and compact local identities through that exact decoder.
  Resource payload recovery uses OTP's weak `NEWER_REFERENCE_EXT` association
  for portable and local direct ETF; encoded bytes never own the payload.

Every shim-lowered Rustler registration has an explicit descriptor baseline of
`1` and `DispatchDescriptorAndBody` ownership, including functions that do not
take `Env`. `Explicit` here is compatibility provenance, not evidence that the
application author measured or selected the cost: it prevents a future
DREAM-native calibration overlay from silently changing stock-Rustler
scheduling. The descriptor owns the ordinary call baseline; a supported
`consume_timeslice` call owns its additional live body charge. Rustler entries
may appear in calibration reports, but remain report-only.

The final performance-isolation audit found no compatibility work on the
pure-BEAM or ordinary DREAM-native path, no scheduler wait on a dirty body, and
no supported Rustler callback under the compatibility runtime locks audited
there. A normal shim call deliberately pays for one process-aware `Env`
dispatch path, argument rooting in one arena, Rustler decode/body/return
conversion, selected root promotion, and a short exact-generation code-server
snapshot. The scheduler may briefly contend on that lock; no user body runs
under it. A dirty call additionally detaches scheduler-owned argv, rehydrates
the worker arena, and detaches completion. It owns its bounded admission
through stock-compatible run-to-completion even after the caller exits.
The public VM-stop control holds an admitted resource-bearing dirty body
through the bounded shutdown, then releases it after the VM has stopped.
The body can still encode its registered resource result, and the abandoned
completion retires the final resource exactly once. VM stop does not join
that worker; no delivery or graceful termination callback is promised for
the abandoned caller.
The linked consumer also kills the original dirty caller while its body is
held, then releases it and requires exact killed termination without a BEAM
continuation. A resource-backed binary retains the old activation after its
other owners exit; old-wrapper decode succeeds, the replacement unloaded
wrapper refuses before decoding, and final release destroys the allocation
once. The same source passes the published Rustler profile on pinned OTP.
Resource registration and the optional load callback execute outside the
code-server lock; resource values use typed leases after generation
validation. Callback veto and panic discard unpublished resource registration,
not ordinary sends already performed. The linked wrapper control requires
callback-entry sends from both rejected outcomes, preservation of the committed
BEAM fallback, and a valid retry that constructs and decodes its resources.

This boundary does not preempt or infer the physical work of custom Rustler
codecs, ETF decode, user bodies, load callbacks, or resource callbacks. Normal
user code can still block its scheduler. The complete path map, component
instruments, and application comparison method are recorded in
[`rustler-performance-isolation.md`](../perf/experiments/rustler-performance-isolation.md).

The high-level profile has no unresolved design gate. The shipped call
capabilities cover scheduling, caller identity and liveness, atom operations,
references, process-name lookup, local-pid NIF delivery, `error_tuple`,
portable ETF decoding, same-VM `LOCAL_EXT`, and weak live-resource recovery in the
contexts itemized above. Exact-generation resource construction and codecs are
supported in ordinary and dirty calls. A selected resource callback may
construct a registered resource and expose its bytes as a resource-backed
binary. The callback document owns the exact native-resource lease without a
copy or raw term; scheduler publication builds the binary under the destination
process owner. Resource-reference encoding and decoding retain the exact
registered generation in the same document authority. `Term::in_env` and
`Reference::in_env` retain Rustler's lifetime-generic source shape within one
checked callback arena. A genuinely independent destination requires the
permanently declined handleless environment family; raw environment
construction and C arguments are permanent boundaries rather than unfinished
verbs.

Every public Rustler 0.37.4 item is classified as supported under the
same-source differential oracle, supported with a source-verified caveat for
behavior Rustler leaves unspecified, or permanently declined with a
compile-time rejection and migration recipe. This is the crate-level
application of
[`scope and completeness`](../stewardship/scope-and-completeness.md).

Rustler resource references and retained binary windows carry the original
typed allocation size through the resource lease. The source-compatible API
does not promise identical userdata layout across backends; separately
allocated buffers are outside that request.

## Non-goals

The general C `erl_nif` ABI, raw `sys` surface, dynamic `.so` loading, and C
dynamic-resource calls are permanently declined by ADR 0025 point 2. Point 3's
curated, allowlisted C shim remains only a future exception behind an
un-re-authorable concrete consumer and its own ADR; this source shim does not
authorize it.

Rustler's `allocator` feature is part of that same raw boundary: upstream
installs a global allocator backed by `enif_alloc` and `enif_free`. DREAM does
not declare the feature, so a crate requesting it receives a Cargo feature
resolution error. Keep Rust's allocator or port allocator-sensitive work to an
explicit DREAM-owned design.

The exact handleless `OwnedEnv::new()` model, process-independent environments,
arbitrary-thread `enif_send`, and Rustler worker APIs coupled to those semantics
are also declined: DREAM supports multiple explicit `Vm`s in one process. Port
that work to `Node` / `ProcessHandle`; detach retained values with
`OwnedTerm`. Exact `SavedTerm` APIs coupled to `OwnedEnv` are therefore
declined, not detached terms as a concept. Rustler's copy between distinct
owned environments is declined with that family; the call-scoped `in_env`
methods retain their generic signatures and checked same-arena behavior.
Retrofitting DREAM cooperative cancellation into an unmodified dirty body is
likewise a non-goal; the shim preserves stock run-to-completion behavior. These
surfaces must fail at compile time with migration guidance rather than
disappear or misbehave silently.
Compile-fail facade tests pin `OwnedEnv`/`SavedTerm`, the worker-spawn family,
raw C modules, the unchecked resource-binary helper, and unrelated
`__private` implementation types as absent. The external-consumer check also
asks Cargo to resolve the declined `allocator` feature and requires that
resolution to fail.
The detailed boundary and certification matrix lives in
[Rustler compatibility ledger](../plans/rustler-shim-ledger.md).

The selected native callback identity query can represent a process-independent
environment without inventing a PID. `Env::pid` retains Rustler's documented
panic for that environment; ordinary and dirty callbacks retain their actual
calling process. Custom tracer callback admission remains a separate runtime
join and is not enabled by this identity representation.

The ordinary selected NIF invocation arena derives its caller-presence bit
from the canonical optional identity query. Process-independent invocation
therefore preserves VM capabilities without marking a tracee as the caller.

Canonical Port callback-document scalars use the same identity projection and
portable hash law as bounded Port nodes. Semantic comparison uses the shared
qualified document view; wire export uses the original Port identity.

`core_rustler` provides a direct zero-staging Rustler execution, resource, and
`serde` bridge backed by `dreamvm-core-bif` and `ColdResourceTable`: an
eight-byte `Copy` `CoreEnv`, sixteen-byte `Copy` `CoreTerm`, lock-free
thread-local VM/domain and module/resource-type epoch caches that hold only
`Weak` references when idle (so dropped VMs release all `OriginAlloc` bytes
immediately), specialized `0..=4` argument frames, call-pinned binary slices,
zero-copy `OwnedBinary::release` handoff for off-heap binaries,
`KeepGuard`-backed `CoreResourceArc` destructors and process monitors, staged
`on_load` resource transactions with allocation-veto rollback, detached
`DirtyCpu`/`DirtyIo` worker slabs executed on lazy-initialized persistent
bounded thread pools (`available_parallelism()` clamped to `1..=64` for
`DirtyCpu`, `16` threads for `DirtyIo`, spawning zero extra threads for
pure-BEAM workloads) with panic containment and dead-caller discard, and direct
`Serializer`/`Deserializer` traversal over stack-inline tuple, sequence, map,
and struct buffers. `#[nif]` and `init!` emit companion
`CoreBifRegistration` and `CoreRustlerModuleInit` descriptors so unchanged
Rustler crates register into both runtime dispatch tables without source edits.

## Verification

```console
cargo nextest run -p rustler --all-features
cargo test -p rustler --doc --all-features doc_pages
cargo xtask check-rustler-oracle
```

The `doc_pages` doctest module compiles and runs every `rust` block in the
Rustler reference pages. Filter one page with
`doc_pages::RustlerFunctions`, `doc_pages::RustlerResources`, or (with the
`serde` feature) `doc_pages::RustlerSerde`.
