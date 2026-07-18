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
  const. This works because a Rustler crate is one module per crate. ADR 0003
  keeps `#[bif]` as *the* BIF surface -- these macros are a pre-processor
  emitting ordinary `#[bif]`, wearing Rustler's names.
- `rustler` (this facade): re-exports the macros, the codec types, and a hidden
  `__private` module of runtime re-exports that `#[bif]`'s facade rewrite routes
  generated paths through (a Rustler crate depends only on `rustler`, never on
  `dreamvm-native`).

## Type surface

Shipped (the common performance-NIF profile the ported NIFs use):

- `Binary<'a>` -- `repr(transparent)` over `&'a [u8]`, zero-copy, `DecodeRef`;
  derefs to `[u8]`. The visible lifetime makes `#[bif]` decode it as a borrow.
- `OwnedBinary` -- owned BEAM binary over `dreamvm-nif::Bytes`, `Encode`.
- `Term` (re-export), `NifResult<T> = Result<T, Exception>`.
- Primitives / `Vec<T>` / `String` / tuples pass straight through DREAM's own
  `Encode`/`Decode`; the shim adds no types for them.

Deferred (not needed by the common profile; each needs a design pass, not a
forced mapping):

- `Env<'a>` and call-scoped verbs -- would map onto DREAM's `EnvOps`.
- A Rustler-shaped `Error` enum + `Encoder`/`Decoder` traits. Rustler's
  `Encoder::encode(&self, Env) -> Term` and `Result`-error-to-raise do not
  forward 1:1 to DREAM's builder-based `Encode`/`Decode` and its
  `Exception`-typed raise arm; a clean mapping needs either `Error = Exception`
  or a `.into()` on `#[bif]`'s error arm.
- `Atom`, resource-free helpers.

## Non-goals (ADR 0025)

Resources / `ResourceArc`, `OwnedEnv` / arbitrary-thread send, dirty-
cancellation semantics, and the C `erl_nif` ABI / dynamic `.so` loading. Source
that uses these gets a clear compile error, not silent misbehaviour.
