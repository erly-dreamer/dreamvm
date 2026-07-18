# dreamvm-rustler-shim (package `rustler`) + dreamvm-rustler-macros

## Purpose

A `rustler`-named drop-in compatibility shim so an **unmodified** high-level
Rustler 0.37 NIF crate compiles and runs on DREAM, up to the permanent semantic
boundaries below. A DREAM build injects a Cargo
`[patch.crates-io] rustler = { path = <this crate> }`, redirecting a crate that
depends on `rustler` to the shim. The same native source then runs on stock
BEAM (real `rustler`) and on DREAM (this shim) -- the dual-run adoption path for
performance-NIF authors (run the suite against DREAM for its clustering/clock
superpowers while keeping BEAM in production).

The package name is literally `rustler` because Cargo `[patch]` cannot rename
the crate it replaces, and `use rustler::...` in the unmodified source must
resolve. It is therefore an external compatibility crate, exempt from the
`dreamvm-` prefix convention (ADR 0006) and from the layer map, exactly like the
other compat/proc-macro crates. It is a workspace member so the gate builds and
lints it; the source bundle auto-includes it for the `[patch]` target.

## Shape

Two crates, one substrate:

- `dreamvm-rustler-macros` (proc-macro): `#[nif]` lowers a Rustler NIF to a
  DREAM `#[bif]` (module from the crate-root const; name/arity derived; fixed
  Rustler-compatible cost provenance described below);
  `init!` binds the BEAM module once via a crate-root `__DREAM_RUSTLER_MODULE`
  const *and* registers a module-keyed `ModuleNifInterception` (below) so the
  wrapper's `-on_load` commits. This works because a Rustler crate is one module
  per crate. ADR 0003 keeps `#[bif]` as *the* BIF surface -- these macros are a
  pre-processor emitting ordinary `#[bif]`, wearing Rustler's names.
- `rustler` (this facade): re-exports the macros, the codec types, and a hidden
  `__private` module of runtime re-exports that `#[bif]`'s facade rewrite routes
  generated paths through (a Rustler crate depends only on `rustler`, never on
  `dreamvm-native`). It depends on `dreamvm-code-server` so `init!` can register
  the module-keyed interception; a rustler crate reaches that registry only
  through this shim.

`init!` accepts Rustler 0.37's module string and its optional function-list
argument, reproducing Rustler's deprecation warning before ignoring that list.
Load callbacks and other trailing options are rejected with compile-time
diagnostics. A faithful callback requires per-VM, per-module-generation
transactional resource registration (commit on `true`; abort on `false` or
panic), so accepting `load = callback` before that lifecycle exists would hide
a semantic difference rather than provide compatibility.

## Module-keyed load_nif interception (a trust-boundary path)

Stock BEAM runs a Rustler crate by loading its `.so`; the wrapper's `-on_load`
calls `erlang:load_nif(Basename, _)` and commits only when it returns `ok`.
DREAM loads no `.so` -- the functions are `#[bif]`s compiled into the build --
so it must answer that `load_nif` some other way. The curated OTP-NIF
replacements register a basename-keyed `NifInterception` that lists every
`*_BIF` and is answered by `.so` basename. The shim cannot: `init!("Mod")`
supplies neither a basename (nothing loads) nor a function list.

So `init!` registers a `ModuleNifInterception` keyed purely on the module. At
`load_nif` time, when no basename interception matches, DREAM keys on the module
executing the call and reports `ok` -- but only when that module actually has
linked `#[bif]`s (`module_has_native_bifs`). This is a deliberate trust
decision, recorded in `docs/stewardship/trust-model.md`: faking module `M`'s
load is sound because `M`'s functions are the developer's own code compiled into
this executable and confirmed present, not an untrusted `.so`; there is no
external `.so` ABI, so a permissive version range is correct and the fake is
narrowly triggered. Today that check is `module_has_native_bifs`, so a bare
`init!` with no `#[nif]` still fails the load. That is a current limitation,
not the final contract: resource-only modules, full `init!` grammar, optional
load callbacks, and per-load-attempt transactional state are required work
described below. The shipped interception is strictly additive: the
basename-keyed path and its verified version ranges are untouched.

## Type surface

Shipped (the common performance-NIF profile the ported NIFs use):

- `Binary<'a>` -- `repr(transparent)` over `&'a [u8]`, zero-copy, `DecodeRef`;
  derefs to `[u8]`. The visible lifetime makes `#[bif]` decode it as a borrow.
- `OwnedBinary` -- owned BEAM binary over `dreamvm-nif::Bytes`, `Encode`.
- `Term<'call>` -- a public `Copy`, invariant handle into the safe normal-call
  arena, not a re-export of DREAM's owning term. The checked direct
  pass-through shape accepts at least one by-value `Term` argument and returns
  a direct `Term`; `get_env` and same-call `in_env` are supported. Generated
  glue routes these calls through the live Env pole even when source omits
  `Env`, roots cloned incoming DREAM terms, and moves the selected root out
  after the brand ends. Body or completion panic raises Rustler's
  `nif_panicked`. Dirty, fallible, nested, cross-environment, and
  thread-transfer term shapes are rejected. `NifResult<T> = Result<T, Error>`
  remains available for the separately checked non-Term paths.
- `Atom` and the `atoms!` macro. `Atom` wraps the env-free
  `erly_symbols::Atom` (which `dreamvm-nif` gives `Encode`/`Decode`), so
  atom-typed NIF arguments and returns flow through `#[bif]`; `atoms!` mirrors
  Rustler's shared-cell + accessor shape but interns env-free (no `OwnedEnv`).
  Fidelity gap: Rustler's `Atom` is `Copy` (a term handle), DREAM's is an
  `Arc<str>`, so the shim's is `Clone` -- the `atoms!` common case (an accessor
  per use site) is unaffected. The env-taking `Atom::from_str(env, s)` /
  `from_bytes` remain term-producing consumers of the shipped normal-call
  arena; receiving an `Env` works, but those constructors do not yet. The
  macro uses the env-free `Atom::from_name`.
- `Error` -- all five Rustler variants. `#[bif]`'s error arm is
  `.into()`-converted (additive: `Exception: Into<Exception>` is the identity),
  and `Error: From -> Exception`, so a `NifResult` flows straight through. The
  **raise** variants are faithful: `BadArg -> error:badarg`,
  `RaiseAtom(a) -> error:a`, `RaiseTerm(t) -> error:Term`. `Error::Atom` (a
  *return* in Rustler -- the bare atom) is faithful too: the `#[nif]` lowering
  folds the `NifResult` before `#[bif]` sees it, so `Err(Error::Atom(s))`
  returns `:s`. `Error::Term` (a *return* of `{error, t}`) is still a loud,
  self-labelled `error:{rustler_shim_return_error, Value}` raise: faithfully
  returning it needs the payload retyped to `Box<dyn Encoder>` and encoded by
  semantic normal-call return glue with the live `Env`. Use
  `Ok({error, reason})` for that convention (byte-identical on both runtimes).
  `RaiseTerm`/`Term` currently box a DREAM `Encode` value (env-free), not
  Rustler's env-threaded `Encoder`.
- Rustler's exact env-threaded `Encoder` and `Decoder<'a>` traits, plus
  `Term::decode`, are available for direct call-scoped use. The shim-local
  value layer covers `Term`, references, sized boxes, all integer widths,
  `bool`, `f32`/`f64`, UTF-8 strings, vectors/slices, unit and tuples through
  arity seven, `Atom`, `Binary`, `LocalPid`, `Reference`, and `BigInt`. It
  intentionally preserves Rustler-specific edges: narrow integers decode
  through the upstream wider width before casting, `f64` accepts only
  integer terms representable as `i64`, `f32` rejects non-finite narrowing,
  and an improper list panics at Rustler's eventual NIF panic boundary.
  Generated `#[nif]` argument and return conversion does not consume these
  traits yet, so this is an additive value foundation rather than custom-codec
  NIF support.
- Primitives / `Vec<T>` / `String` / tuples pass straight through DREAM's own
  `Encode`/`Decode` in generated NIFs today. This transitional macro path is
  separate from the Rustler-local value implementations above.
- Leaf types (roadmap 4): `BigInt` (re-exported `num_bigint::BigInt`, codec
  already in `dreamvm-nif`), `LocalPid`/`Reference` (codec newtypes over
  `erly_symbols::Pid`/`Ref`; `is_alive`/`make_ref` are env verbs, deferred),
  `Binary::make_subbinary` (env-free zero-copy subslice), and `OwnedBinary`
  mutation (`new` + zeroed alloc, `as_mut_slice`, `realloc`/`realloc_or_copy`)
  over an owned growable buffer.
- Scheduling: `#[nif(schedule = "Normal" | "DirtyCpu" | "DirtyIo")]` maps
  the dirty classes to DREAM's `dirty_cpu`/`dirty_io` and leaves `Normal` on
  the scheduler. An unmodified Rustler dirty body has no token
  parameter; DREAM's dirty `#[bif]` contract requires a trailing
  `token: CancelToken`, so the `#[nif]` lowering synthesizes and ignores it.
  Ignoring the token reproduces stock-BEAM run-to-completion (a dirty NIF is not
  cancellable), so the dual run holds; native `#[bif]`s keep their own
  cancellation lever. `Normal`, `DirtyCpu`, and `DirtyIo` compose with
  fallible `NifResult<T>` returns, and repeated `name` / `schedule` options use
  Rustler's last-value-wins behavior. After resolving overrides, the actual
  exported NIF name (or the Rust function identifier by default) must contain
  only non-control ASCII, matching Rustler 0.37. Retrofitting cancellation into
  an unmodified body stays a non-goal (below).
- `Env<'call>` for the bounded first verb
  `rustler::schedule::consume_timeslice(env, percent)`. `Env` must be the first
  Rust parameter and is excluded from BEAM arity; a later or second `Env` is a
  compile error, matching Rustler 0.37 codegen. A normal call carries a fresh,
  invariant-lifetime arena identity and capability over the live `EnvOps`:
  release-OTP's
  `1..=100` clamp is applied, `40 * percent` reductions are charged, and the
  post-charge yield state is returned. A dirty call constructs a no-op `Env`
  inside the worker and returns `false`, matching
  `erl_nif.c::enif_consume_timeslice`; dirty Env carries no term arena. Nothing
  is stored in TLS or retained after the body returns. This does not make term
  construction or the other `Env` verbs available.

Every shim-lowered Rustler registration has an explicit descriptor baseline of
`1` and `DispatchDescriptorAndBody` ownership, including functions that do not
take `Env`. `Explicit` here is compatibility provenance, not evidence that the
application author measured or selected the cost: it prevents a future
DREAM-native calibration overlay from silently changing stock-Rustler
scheduling. The descriptor owns the ordinary call baseline; a supported
`consume_timeslice` call owns its additional live body charge. Rustler entries
may appear in calibration reports, but remain report-only.

Required but not yet shipped (each needs its named design or implementation
proof, not a forced mapping):

- The remaining `Env<'a>` verbs and term-producing arena consumers. The
  shipped handle carries `consume_timeslice` plus the identity/root capability
  needed by direct Term pass-through; term construction, `send`,
  `whereis_pid`, `binary_to_term`, `make_ref`, and the env-taking Atom
  constructors (`from_str`/`from_bytes`) still require their named designs.
- Generated `#[nif]` conversion through the shipped env-threaded
  `Encoder`/`Decoder` value layer, which is what makes a custom struct codec a
  NIF argument or return. Rustler's `Encoder::encode(&self, Env) -> Term` and
  owned-`Term` `Decoder::decode` do not forward 1:1 to DREAM's builder-based
  `Encode` / `TermRef`-based `DecodeRef`. The remaining blocker is trait
  coherence, not term construction: the orphan rule bars blanket-implementing
  DREAM's `Encode` / `Decode` for a foreign `T: Encoder` / `Decoder`, so the
  `#[nif]` lowering must take over argument/return conversion from `#[bif]`.
  The shipped foundation is a safe call-scoped arena that owns incoming and
  constructed DREAM terms; Rustler's invariant `Term<'call>` is a `Copy`,
  call-bound handle into that storage, not an owned DREAM term with a
  decorative phantom lifetime.

  The representation now has its first public consumer. The
  arena is an append-only chain of fixed-size chunks. Each chunk contains
  `OnceLock<dreamvm_term::Term>` roots and one
  `OnceLock<Box<next chunk>>` link. Moving a term into an unset root gives it a
  stable address while later roots and chunks are appended. The arena does not
  rebuild a term moved into a root. Direct incoming arguments must first clone
  the owning DREAM term because the Env-pole ABI supplies an argument slice by
  reference. Production `unsafe-arena` clones preserve shared compound
  backing; the safe fallback may rebuild compound values. Promotion itself
  moves the selected root without another clone. No raw pointer or `unsafe`
  operation participates in this ownership proof.

  A higher-ranked scope driver creates a fresh invariant brand for each call.
  Only that branded scope can create copyable handles, and the driver's return
  type cannot mention the brand. A branded completion sink may select one
  handle by its root location; after the higher-ranked body ends, the driver
  consumes the arena and moves that root into a lifetime-independent result.
  It does not clone the completed graph. All other roots drop normally,
  including during panic unwinding. Cloned scope values retain the same call
  identity; a fresh or nested driver has a different identity.

  The arena, scope, handles, and completion sink are deliberately `!Send` and
  `!Sync`. A raw `dreamvm_term::Term` is process-local, and the call foundation
  must not weaken that boundary. A promoted raw term therefore remains
  scheduler-thread-local; a later integration that needs a thread handoff must
  use DREAM's detached ownership boundary rather than making the arena
  transferable. Dirty Term lowering remains rejected. The direct normal-call
  argument, user body, and final promotion use one call lifetime, and safe Rust
  prevents handles and borrows escaping arena destruction. Future
  construction, decode, and error encoding must join that same lifetime rather
  than opening another ownership route.
  Primitive/`String`/`Vec`/tuple values already satisfy both the transitional
  DREAM macro codec and the new Rustler-local value traits. A bespoke
  `impl Encoder for MyStruct` can be used directly with a call-scoped `Env`,
  but is not yet accepted as a generated NIF return. Rustler-specific
  coercions and wire semantics belong in shim-local `Encoder`/`Decoder`
  implementations and generated glue;
  [`dreamvm-nif`](dreamvm-nif.md) remains the native SDK codec and is not
  changed globally to emulate Rustler. The full analysis is in the
  [completion roadmap](../rust-interop/18-rustler-shim-roadmap.md).
- Faithful `Error::Term(T: Encoder)` return is gated on retyping its current
  DREAM-codec payload and adding semantic normal-call `NifReturnable`/raw-Env
  macro integration on the shipped value layer. (Faithful `Error::Atom`
  shipped via the `#[nif]` fold; see the `Error` entry.)
- Leaf types gated on the `Env`/`Encoder` work (roadmap 4 tail): `NewBinary`
  (`NewBinary::new(env, size)` takes an `Env`); `path`/`ErlOption`/`Truthy`
  (Rustler `Encoder`/`Decoder` impls -- `ErlOption`/`Truthy` are shim-owned so a
  DREAM-codec reimpl is orphan-clear, but `Path`/`PathBuf` are foreign, so their
  codec needs the remaining generated conversion seam); iolist decode
  (`Binary::from_iolist(env, term)` / `Term::decode_as_binary` are env/term
  threaded, though `dreamvm-nif`'s `IoData` is the substrate); and `MapIterator`
  (needs a public pair-cursor in `dreamvm-nif` plus the loud map-**order**
  caveat -- DREAM orders map keys canonically, OTP by atom-table index, so an
  order-sensitive fold can legitimately diverge across the dual run).
- Full `init!` parsing and optional load callbacks. Rustler registers collected
  resource types before invoking the callback. DREAM must instead stage only
  the candidate module generation's loaded state and resource types, invoke
  the callback once for that load attempt, commit on `true`, and abort on
  `false` or panic without mutating the process-global BIF inventory or an
  earlier committed generation. This also removes the current zero-function
  resource-only-module limitation.
- `Resource` / `ResourceArc`. Resources are part of ADR 0025's Rust-native
  spine and are required for shim completion, but DREAM's current
  mutex/close-oriented `Resource<T>` is not a 1:1 facade for Rustler's
  immutable resource identity. The design must prove one identity across Rust
  and BEAM handles, exactly-once final payload destruction, a defined callback
  context and panic boundary, multiple arbitrary target monitors with
  independent demonitor, and resource-binary aliasing that keeps the
  allocation alive. Target death invokes `down`; it does not close or destroy
  the resource, so DREAM's single-owner close cleanup is not that mechanism.

A design gate is an interim state, not a completion classification. At
completion every public Rustler 0.37 item is either supported under the
same-source differential oracle, supported with a source-verified caveat for
behavior Rustler leaves unspecified, or permanently declined with a
compile-time rejection and migration recipe. No option or callback may be
silently ignored, and no unresolved design gate may remain. This is the
crate-level application of
[`scope and completeness`](../stewardship/scope-and-completeness.md).

## Non-goals

The general C `erl_nif` ABI, raw `sys` surface, dynamic `.so` loading, and C
dynamic-resource calls are permanently declined by ADR 0025 point 2. Point 3's
curated, allowlisted C shim remains only a future exception behind an
un-re-authorable concrete consumer and its own ADR; this source shim does not
authorize it.

The exact handleless `OwnedEnv::new()` model, process-independent environments,
arbitrary-thread `enif_send`, and Rustler worker APIs coupled to those semantics
are also declined: DREAM supports multiple explicit `Vm`s in one process. Port
that work to `Node` / `ProcessHandle`; detach retained values with
`OffHeapTerm`. Exact `SavedTerm` APIs coupled to `OwnedEnv` are therefore
declined, not detached terms as a concept. Retrofitting DREAM cooperative
cancellation into an unmodified dirty body is likewise a non-goal; the shim
preserves stock run-to-completion behavior. These surfaces must fail at compile
time with migration guidance rather than disappear or misbehave silently.
The detailed boundary and certification matrix lives in
[`18-rustler-shim-roadmap.md`](../rust-interop/18-rustler-shim-roadmap.md).
