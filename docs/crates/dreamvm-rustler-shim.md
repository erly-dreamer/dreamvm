# dreamvm-rustler-shim (package `rustler`) + dreamvm-rustler-macros

## Purpose

A `rustler`-named drop-in compatibility shim so an **unmodified** Rustler NIF
crate compiles and runs on DREAM. A DREAM build injects a Cargo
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
  DREAM `#[bif]` (module from the crate-root const, name/arity/cost derived);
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
narrowly triggered (a bare `init!` with no `#[nif]` still fails the load). It is
strictly additive: the basename-keyed path and its verified version ranges are
untouched.

## Type surface

Shipped (the common performance-NIF profile the ported NIFs use):

- `Binary<'a>` -- `repr(transparent)` over `&'a [u8]`, zero-copy, `DecodeRef`;
  derefs to `[u8]`. The visible lifetime makes `#[bif]` decode it as a borrow.
- `OwnedBinary` -- owned BEAM binary over `dreamvm-nif::Bytes`, `Encode`.
- `Term` (re-export), `NifResult<T> = Result<T, Error>`.
- `Atom` and the `atoms!` macro. `Atom` wraps the env-free
  `erly_symbols::Atom` (which `dreamvm-nif` gives `Encode`/`Decode`), so
  atom-typed NIF arguments and returns flow through `#[bif]`; `atoms!` mirrors
  Rustler's shared-cell + accessor shape but interns env-free (no `OwnedEnv`).
  Fidelity gap: Rustler's `Atom` is `Copy` (a term handle), DREAM's is an
  `Arc<str>`, so the shim's is `Clone` -- the `atoms!` common case (an accessor
  per use site) is unaffected. The env-taking `Atom::from_str(env, s)` /
  `from_bytes` land with the `Env` design pass (unreachable until a NIF can
  receive an `Env`); the macro uses the env-free `Atom::from_name`.
- `Error` -- all five Rustler variants. `#[bif]`'s error arm is
  `.into()`-converted (additive: `Exception: Into<Exception>` is the identity),
  and `Error: From -> Exception`, so a `NifResult` flows straight through. The
  **raise** variants are faithful: `BadArg -> error:badarg`,
  `RaiseAtom(a) -> error:a`, `RaiseTerm(t) -> error:Term`. `Error::Atom` (a
  *return* in Rustler -- the bare atom) is faithful too: the `#[nif]` lowering
  folds the `NifResult` before `#[bif]` sees it, so `Err(Error::Atom(s))`
  returns `:s`. `Error::Term` (a *return* of `{error, t}`) is still a loud,
  self-labelled `error:{rustler_shim_return_error, Value}` raise: faithfully
  returning it needs the arbitrary payload encoded, which is gated on the
  Encoder bridge. Use `Ok({error, reason})` for that convention (byte-identical
  on both runtimes). `RaiseTerm`/`Term` box a DREAM `Encode` value (env-free),
  not Rustler's env-threaded `Encoder`.
- Primitives / `Vec<T>` / `String` / tuples pass straight through DREAM's own
  `Encode`/`Decode`; the shim adds no types for them.
- Leaf types (roadmap 4): `BigInt` (re-exported `num_bigint::BigInt`, codec
  already in `dreamvm-nif`), `LocalPid`/`Reference` (codec newtypes over
  `erly_symbols::Pid`/`Ref`; `is_alive`/`make_ref` are env verbs, deferred),
  `Binary::make_subbinary` (env-free zero-copy subslice), and `OwnedBinary`
  mutation (`new` + zeroed alloc, `as_mut_slice`, `realloc`/`realloc_or_copy`)
  over an owned growable buffer.
- Dirty NIFs: `#[nif(schedule = "DirtyCpu" | "DirtyIo")]` maps to DREAM's
  `dirty_cpu`/`dirty_io`. An unmodified Rustler dirty body has no token
  parameter; DREAM's dirty `#[bif]` contract requires a trailing
  `token: CancelToken`, so the `#[nif]` lowering synthesizes and ignores it.
  Ignoring the token reproduces stock-BEAM run-to-completion (a dirty NIF is not
  cancellable), so the dual run holds; native `#[bif]`s keep their own
  cancellation lever. Retrofitting cancellation into an unmodified body stays a
  non-goal (below).

Deferred (not needed by the common profile; each needs a design pass, not a
forced mapping):

- `Env<'a>` and call-scoped verbs -- would map onto DREAM's `EnvOps`. This also
  gates the env-taking `Atom` constructors (`from_str`/`from_bytes`).
- The env-threaded `Encoder`/`Decoder` traits for *custom struct* (de)coding.
  Rustler's `Encoder::encode(&self, Env) -> Term` and owned-`Term`
  `Decoder::decode` do not forward 1:1 to DREAM's builder-based `Encode` /
  `TermRef`-based `DecodeRef`. The blocker is trait coherence, not term
  construction: the orphan rule bars blanket-implementing DREAM's `Encode` /
  `Decode` for a foreign `T: Encoder` / `Decoder`, so the `#[nif]` lowering must
  take over argument/return conversion from `#[bif]`, plus a `Term<'a>` phantom
  brand for source compatibility. Primitive/`String`/`Vec`/tuple/`Bytes` values
  already satisfy `Encode`, so they work today; a bespoke `impl Encoder for
  MyStruct` does not. Full analysis in
  `docs/rust-interop/18-rustler-shim-roadmap.md`.
- Faithful `Error::Term(T: Encoder)` return is gated on the Encoder bridge
  above, since its payload is an arbitrary `T`. (Faithful `Error::Atom` shipped
  via the `#[nif]` fold; see the `Error` entry.)
- Leaf types gated on the `Env`/`Encoder` work (roadmap 4 tail): `NewBinary`
  (`NewBinary::new(env, size)` takes an `Env`); `path`/`ErlOption`/`Truthy`
  (Rustler `Encoder`/`Decoder` impls -- `ErlOption`/`Truthy` are shim-owned so a
  DREAM-codec reimpl is orphan-clear, but `Path`/`PathBuf` are foreign, so their
  codec needs the Encoder bridge's conversion seam); iolist decode
  (`Binary::from_iolist(env, term)` / `Term::decode_as_binary` are env/term
  threaded, though `dreamvm-nif`'s `IoData` is the substrate); and `MapIterator`
  (needs a public pair-cursor in `dreamvm-nif` plus the loud map-**order**
  caveat -- DREAM orders map keys canonically, OTP by atom-table index, so an
  order-sensitive fold can legitimately diverge across the dual run).

## Non-goals

The C `erl_nif` ABI / dynamic `.so` loading (ADR 0025 point 2) and `OwnedEnv` /
arbitrary-thread send (ADR 0025 point 6) are declined by ADR 0025 itself.
Resources / `ResourceArc` are part of the native-boundary *spine* per ADR 0025
point 1; they are scoped out of the shim by the 2026-07-18 profile decision
(`docs/design/bif-authoring-ergonomics.md`), not by ADR 0025. "Dirty-
cancellation semantics" -- retrofitting cancellation into unmodified NIF bodies
-- is likewise scoped out by that decision rather than named in ADR 0025's text.
Source that uses any of these gets a clear compile error, not silent
misbehaviour. Revival paths and effort classes are mapped in
`docs/rust-interop/18-rustler-shim-roadmap.md`.
