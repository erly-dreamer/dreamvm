# Rustler shim: roadmap for the remaining surface

This document maps the rest of the Rustler compatibility surface against what
the `rustler`-named drop-in shim already delivers, so the work can be picked up
later without re-deriving the analysis. It is a design and sequencing document;
nothing here is scheduled.

Authorities: the shim's scope doc
(`docs/crates/dreamvm-rustler-shim.md`), the BIF-authoring decision
(`docs/design/bif-authoring-ergonomics.md`, 2026-07-18) that made Rustler
compatibility a prioritized on-ramp scoped to the common performance profile,
and ADR 0025, which fixed the Rust-native boundary as the spine and put the C
`erl_nif` ABI permanently out of scope. ADR 0025's original point 6 ("rustler
compatibility is a migration guide, not an API shim") was revisited by the
2026-07-18 decision on adoption grounds; the shim is that revisit, deliberately
scoped, and this roadmap is the map of what the scope excluded.

All Rustler API claims below were verified against the real Rustler 0.37.0
source (the crates.io registry copy under
`~/.cargo/registry/src/.../rustler-0.37.0/`, with `rustler_codegen` 0.37.4 as
its resolved proc-macro crate) -- the same sources the ported-nif example's
stock-BEAM oracle build compiles.

## The baseline: what landed

An unmodified Rustler NIF crate -- `use rustler::...`, `#[rustler::nif]`,
`rustler::init!` -- compiles through the shim and runs on DREAM. A DREAM build
injects `[patch.crates-io] rustler = { path = ... }`; the shim carries the
package name `rustler` and version 0.37.0 so a consumer's `rustler = "=0.37.0"`
pin binds. `#[nif]` lowers to DREAM's `#[bif]` (ADR 0003: `#[bif]` stays the
one canonical surface; the shim macros are a pre-processor wearing Rustler's
names), and `init!` registers a module-keyed `load_nif` interception so the
wrapper module's `-on_load` commits without any `.so`.

The proof is `examples/ported-nif/`: one unmodified `native/rustler/src/lib.rs`
builds against real Rustler on stock BEAM and against the shim on DREAM, and
`cargo xtask check-ported-nif` compares the two corpus runs as ETF bytes --
byte-identical. That is the differential discipline (ADR 0008) every item below
must extend: a surface slice is "done" when the dual-run oracle covers it.

| Piece | State | Where |
| --- | --- | --- |
| Drop-in `[patch]` shim, package `rustler` 0.37.0 | landed | `crates/dreamvm-rustler-shim/` |
| `#[nif]` / `init!` lowering to `#[bif]` | landed | `crates/dreamvm-rustler-macros/src/lib.rs` |
| Module-keyed `load_nif` interception | landed | `crates/dreamvm-code-server/src/nif_interception.rs` (`ModuleNifInterception`, `module_has_native_bifs`) |
| Common-type profile: primitives, `String`, `Vec<T>`, tuples, `Option`, `Result`, `HashMap`/`BTreeMap`, i128/u128, `bool`, `()` | landed | pass-through to `dreamvm-nif`'s `Encode`/`Decode` |
| `Binary<'a>` (zero-copy), `OwnedBinary` | landed | shim wrappers over `dreamvm-nif` `DecodeRef` / `Bytes` |
| Fallibility: `NifResult<T>`, 5-variant `Error`, `From<Error> for Exception`, `#[bif]` `.into()` error arm | landed | shim `Error`; raise variants faithful, return variants loud (section 3) |
| Dirty scheduling keyword: `schedule = "DirtyCpu"/"DirtyIo"` -> `dirty_cpu`/`dirty_io` | keyword only | shim macros; body contract gap in section 4 |
| Dual-run ETF differential | landed | `examples/ported-nif/`, `cargo xtask check-ported-nif` |

## Classes

Each remaining item carries one class:

- **reachable** -- bounded work; buildable when wanted, no open design
  question.
- **10x / design-pass** -- needs a real design decision first; implementing
  without the decision produces a half-baked abstraction.
- **non-goal** -- declined by ADR or recorded decision; a revival needs a new
  trigger, not a bigger backlog entry.

Items are ordered by value-to-effort: highest-value reachable work first,
design-gated work in the middle, non-goals last.

## 1. `Atom` and the `atoms!` macro

Class: **reachable**. Effort: small (a couple of days including oracle
coverage).

Rustler's `Atom` (rustler `src/types/atom.rs`) is a copyable atom handle with
`Atom::from_str(env, s)` / `Atom::from_bytes(env, bytes)` constructors,
`Encoder`/`Decoder` impls, and `PartialEq<Term>`. The workhorse is the
`atoms!` macro (same file): it generates `OnceLock`-cached functions returning
`Atom`s, initializing all siblings on first call inside a throwaway
`OwnedEnv::new().run(...)`. Nearly every real Rustler crate uses
`rustler::atoms! { ok, error, ... }` for its return vocabulary.

DREAM's mapping is *simpler* than Rustler's: atom identity is
`erly_symbols::Atom`, which is env-free, and `dreamvm-nif` already ships
`Encode`/`Decode` for it (`crates/dreamvm-nif/src/lib.rs`). The shim's
`Error::From` impl already builds atoms this way. The macro is expanded by the
shim itself on DREAM builds (unmodified source calls `rustler::atoms!`, and
`[patch]` makes that the shim's `atoms!`), so the shim's `macro_rules!` can
expand to env-free `erly_symbols::Atom` interning with the same `OnceLock`
shape -- no `OwnedEnv` needed. A shim `Atom` newtype over `erly_symbols::Atom`
with DREAM `Encode`/`Decode` completes it: atom-typed NIF args and returns then
flow through `#[bif]` unchanged.

The constructor forms taking an `Env` parameter (`Atom::from_str(env, s)`)
need *an* `Env` type to exist in the shim signature, but nothing more than a
lifetime-branded unit until section 5 gives `Env` real verbs; the env argument
is unused on DREAM.

Value: high. This is the single most common piece of Rustler vocabulary the
shim still rejects.

## 2. Faithful `Error::Atom` return

Class: **reachable**. Effort: small-medium (a macro-lowering slice plus
differential coverage).

Ground truth from rustler `src/error.rs` (`NifReturnable::into_returned`): the
two return-shaped variants are genuine *returns*, not raises --

- `Error::Atom(s)` makes the NIF return the **bare atom** (`NifReturned::Term`
  of the encoded atom). Note: the `Debug` impl in the same file prints it as
  `{error, s}`, which is misleading; the returned value is the atom alone.
- `Error::Term(t)` makes the NIF return the tuple `{error, t}`.

Today the shim maps both to a loud, self-labelled raise
(`error:{rustler_shim_return_error, Value}`) because `#[bif]`'s `Err` arm can
only raise (`crates/dreamvm-rustler-shim/src/lib.rs`, `From<Error> for
Exception`). Loud-over-silent was the right call, but faithfulness is
reachable for the `Atom` variant: the `#[nif]` lowering already owns the
function it emits, so it can wrap a `NifResult<T>`-returning body in generated
glue that matches the result *before* `#[bif]` sees it -- `Ok(v)` encodes `v`,
`Err(Error::Atom(s))` encodes the bare atom as the return term, and the raise
variants keep flowing through the exception arm. `#[bif]` bodies can already
produce term-typed returns, so no `#[bif]` change is required; this is a
shim-macro slice.

`Error::Term(Box<dyn Encoder>)` is the same match arm, but the payload is an
arbitrary `T: Encoder` -- Rustler's env-threaded trait. Faithful support for it
is therefore **coupled to the section 5 bridge** and inherits that class. Until
then the shim's `Box<dyn dreamvm_nif::Encode>` variant covers values built from
the already-supported codec types.

## 3. Dirty NIFs: the body-contract gap

Class: **reachable** (the compile gap); the underlying cancellation-semantics
divergence stays a recorded non-goal. Effort: small (roughly a day of macro
work plus a dual-run fixture).

Rustler's dirty support is a scheduling flag only: `SchedulerFlags::DirtyCpu /
DirtyIo` (rustler `src/schedule.rs`) passed via `#[nif(schedule = "DirtyCpu")]`
(`rustler_codegen src/nif.rs`). The NIF body is an ordinary function; BEAM
dirty NIFs run to completion and are not cancellable.

The shim already maps the keyword (`dreamvm-rustler-macros/src/lib.rs` rewrites
`DirtyCpu`/`DirtyIo` to `#[bif(schedule = "dirty_cpu"/"dirty_io")]`), but
DREAM's dirty `#[bif]` contract differs in the body: it takes owned arguments
plus a **trailing `token: CancelToken` parameter** (`dreamvm-bif-macro`'s
documented dirty contract; the macro hard-errors when the parameter count is
not arity + 1). An unmodified dirty Rustler NIF has no token parameter, so
today it fails to compile -- a clear error, per the shim's posture, but a
source change on exactly the crates the on-ramp targets.

The bounded fix: the `#[nif]` lowering synthesizes an outer function that
accepts and ignores the token, then calls the user's body unchanged. Ignoring
the token is not a cheat -- it reproduces stock-BEAM semantics exactly (a dirty
NIF whose caller dies still runs to completion; the result is discarded), so
the dual-run contract holds. What it costs is DREAM's own cancellation lever
for these particular BIFs, which native-authored dirty `#[bif]`s keep.

Attribution note for precision: the shim scope doc and the 2026-07-18 decision
record "dirty-cancellation semantics" as a non-goal citing ADR 0025. ADR
0025's own text does not name cancellation; what it fixes is the Rust-native
boundary itself. Read the recorded non-goal as: *retrofitting cancellation
into unmodified Rustler bodies* is out -- a body that does not know about the
token cannot be given cancellation points. The compile-gap fix above does not
touch that.

## 4. The rest of the leaf-type surface

Class: **reachable** per row, with two flagged caveats. Effort: each row is
small; the batch is perhaps a week including oracle coverage.

| Rustler API (0.37.0 source) | DREAM substrate | Read |
| --- | --- | --- |
| `LocalPid` (`src/types/local_pid.rs`) | `erly_symbols::Pid` has `Encode`/`Decode` in `dreamvm-nif` | Newtype + codec: small. `LocalPid::is_alive(env)` and `Env::whereis_pid` are env verbs -- they land with section 5's `Env`. |
| `Reference<'a>` (`src/types/reference.rs`, a `Term` wrapper; `Env::make_ref`) | `erly_symbols::Ref` has `Encode`/`Decode` in `dreamvm-nif` | Small; `make_ref` is an env verb (section 5). |
| `MapIterator` (`src/types/map.rs`; double-ended, paired forward/reverse cursors) | `dreamvm-nif` walks both map reprs internally (`walk_map_pairs` over sorted-map and HAMT views) | Mechanically small once a public pair-cursor exists. **Caveat:** iteration *order* is observable, and DREAM's map ordering does not match C BEAM's on all inputs (DREAM orders map keys canonically; OTP's flatmap order follows atom-table index). A crate that folds a map into an order-sensitive result can legitimately diverge across the dual run. Document it loudly with the type. |
| `Binary::make_subbinary` (`src/types/binary.rs`) | shim `Binary<'a>` is `&[u8]` | Trivial: a subslice, zero-copy by construction. |
| `OwnedBinary` mutation: `as_mut_slice`, `realloc`, `realloc_or_copy` (`src/types/binary.rs`) | shim `OwnedBinary` wraps `dreamvm_nif::Bytes` | Small: back it with a growable buffer pre-encode. |
| `NewBinary<'a>` (`src/types/binary.rs`; write-in-place then freeze) | same | Small; on DREAM it is a builder over owned bytes. |
| `Term::decode_as_binary` / `Binary::from_iolist` (`src/term.rs`, `src/types/binary.rs`) | DREAM's iolist flattening lives in the BIF layer | Medium-small: expose a flatten seam to the shim. |
| `BigInt` (`src/types/big_int.rs`, `big_integer` feature) | `Term::bigint`; `num_bigint` is already in-tree (`dreamvm-nif` uses it for u64/i128 encoding) | Small. |
| `path`, `truthy`, `ErlOption` (`src/types/path.rs`, `truthy.rs`, `erlang_option.rs`) | plain codec sugar | Small each. |
| `serde` integration (`src/serde/`, `serde` feature) | -- | An `Encoder`/`Decoder` consumer; **gated on section 5**. |

Second caveat, applying to the whole table: every row is only "done" with a
ported-nif corpus extension exercising it on both runtimes. The table's effort
figures include that.

## 5. The env-threaded `Encoder`/`Decoder` bridge (the crux)

Class: **10x / design-pass**. Effort: a real design pass (a short design doc
deciding the three questions below), then on the order of one to two weeks of
implementation and differential coverage.

This is the spine of everything left in the derive and custom-codec space.
Rustler's codec is env-threaded, lifetime-bound, and return-based:

- `trait Encoder { fn encode<'a>(&self, env: Env<'a>) -> Term<'a>; }` and
  `trait Decoder<'a>: Sized + 'a { fn decode(term: Term<'a>) ->
  NifResult<Self>; }` (rustler `src/types/mod.rs`).
- `Term<'a>` is a copyable `(NIF_TERM, Env<'a>)` pair whose lifetime is made
  *invariant* through the env's `PhantomData<*mut &'a u8>` brand (rustler
  `src/term.rs`, `src/env.rs`) -- the whole safety story is "a term cannot
  leave its env".

DREAM's codec is owned and sink-based: `Encode::encode(&self, &mut
TermBuilder)` pushes into a sink, `Decode`/`DecodeRef` pull from a `TermRef`,
and `dreamvm_term::Term` is owned and lifetime-free
(`crates/dreamvm-nif/src/traits.rs`).

One prior assumption should be corrected before designing: DREAM's
`TermBuilder` is **not** a push-stack you cannot extract sub-terms from. It is
a single-slot sink (`out: Option<Term>`; `produce` exactly once, `finish`
takes it -- `crates/dreamvm-nif/src/lib.rs`), and DREAM's own composite
encoders already obtain finished sub-terms mid-expression through a scratch
builder: `encode_to_term(elem)` inside the `Vec<T>` and map impls builds each
element to a completed `Term` and assembles with `Term::cons` /
`Term::map_from_pairs`. So the "encode into a scratch owned Term, then wrap"
option is not merely viable -- it is the existing internal pattern, and a
`TermBuilder` redesign is unnecessary. `x.encode(env) -> Term<'a>` can be
implemented today as "scratch-encode to an owned `Term`, brand it with the
env's lifetime". Construction goes through the ambient term arena (ADR 0028),
which is installed on native callbacks and scheduler threads -- i.e.
everywhere a NIF body runs -- so mid-call sub-term construction is safe.

What actually forces the design pass is three decisions:

**(a) The `Term<'a>` newtype.** Source compatibility needs the shim's `Term`
to take a lifetime parameter (unmodified crates write `Term<'a>` in
signatures), which today's re-export of lifetime-free `dreamvm_term::Term`
cannot satisfy. The shape is a phantom-branded newtype -- `Term<'a>(owned
Term, PhantomData<...>)` mirroring Rustler's invariance trick -- threaded
through the shim's entire public surface: `Binary<'a>` construction,
`decode()` entry points, `Encoder`/`Decoder` signatures, `Env::error_tuple`,
all of it. The decision is what the brand means on DREAM (where owned terms
are *not* env-bound): the honest answer is "nothing at runtime, everything for
source compatibility", and the design doc should say so explicitly so nobody
later invents safety semantics for it. A sub-decision: the decode path sees
`TermRef<'_>` borrows (call-slot backed), while the newtype wraps an owned
`Term`; borrowing decoders like `Binary<'a>` need the backing lifetime to
survive the wrap, which is where the real lifetime plumbing lives.

**(b) `Env` and its verbs.** With (a) settled, `Env<'a>` is a branded handle
carrying whatever call-scoped capability the verbs need. Rustler's `Env`
surface (`src/env.rs`) is small: `error_tuple`, `send`, `whereis_pid`,
`binary_to_term`, `make_ref` (via `Reference`), plus being the token `Encoder`
demands. `error_tuple` and encode support need no VM access at all;
`send`/`whereis_pid`/`make_ref` map onto DREAM's call-scoped `EnvOps` (the
`#[bif]` `wants_env` seam). The decision is how the `#[nif]` lowering supplies
it: detect an `Env` first parameter in the user's signature (Rustler's
convention) and lower it to `wants_env`.

**(c) Trait bridging under coherence -- the genuinely hard part.** The shim
can define its own `Encoder`/`Decoder<'a>` traits and blanket-implement them
over DREAM's codec one way (`impl<T: dreamvm_nif::Encode> Encoder for T` is
legal: `Encoder` is the shim's local trait). The *reverse* direction is the
trap: `#[bif]`'s generated glue converts arguments and returns via DREAM's
`Decode`/`Encode` bounds, and the orphan rule forbids the shim from
blanket-implementing those foreign traits for `T: Decoder` (uncovered type
parameter), while the dependency direction forbids `dreamvm-nif` from naming
the shim's traits. So a user's bespoke `impl Encoder for MyStruct` can never
satisfy the bounds `#[bif]` asks for. The consequence: the `#[nif]` lowering
must stop delegating argument/return conversion to `#[bif]`'s trait bounds and
generate its own conversion glue against the shim traits -- hand `#[bif]` raw
term-typed arguments and a term-typed return, and do `Decoder`-based decode /
`Encoder`-based encode inside the generated body. That is a macro-architecture
decision (it moves the conversion seam from `#[bif]` into the shim for
shim-lowered functions only), and it is the reason this item is a design pass
rather than a patch.

Primitives, `String`, `Vec`, tuples, and `Bytes` already flow through DREAM's
codec today; this bridge exists solely for *bespoke* `impl Encoder`/`Decoder`
blocks and for everything section 6 generates.

## 6. The derive ecosystem

Class: **10x / design-pass by inheritance** -- the derives are bounded work,
but every one of them generates impls of the section 5 traits, so they are
gated on that design decision. Effort once the bridge lands: roughly one to
two weeks for the full set with per-derive differential fixtures.

This is the **highest-value remaining piece**. Real Rustler crates lean on the
derives for their argument and return types far more than on hand-written
codec impls. All of them live in `rustler_codegen` 0.37.4 (re-exported through
`rustler`), and all expand to `Encoder`/`Decoder` impls
(`rustler_codegen/src/encode_decode_templates.rs`) -- on DREAM builds the
shim's own same-named proc-macro derives expand instead, exactly like the
`#[nif]` macro today.

Per-derive read (source: `rustler_codegen/src/`):

| Derive | Wire shape | Effort after the bridge |
| --- | --- | --- |
| `NifMap` (`map.rs`) | struct <-> map with atom field keys | Small: DREAM has map codecs; the derive is field iteration. |
| `NifTuple` (`tuple.rs`) | struct <-> fixed-arity tuple | Small. |
| `NifRecord` (`record.rs`) | struct <-> `{tag, fields...}` tuple via `#[tag = "..."]` | Small-medium (tag handling, arity checks). |
| `NifStruct` (`ex_struct.rs`) | struct <-> Elixir struct: map plus `__struct__` atom (module from `#[module = "..."]`) | Small-medium; reuses `NifMap` machinery plus the module-atom key. |
| `NifException` (`ex_struct.rs`, exception flag) | as `NifStruct` plus `__exception__` | Small on top of `NifStruct`. |
| `NifUnitEnum` (`unit_enum.rs`) | unit variants <-> snake_case atoms | Small. |
| `NifTaggedEnum` (`tagged_enum.rs`) | unit variants as atoms; data variants as `{tag, values...}` tuples | Medium -- the largest derive; mixed shapes and the widest fixture matrix. |
| `NifUntaggedEnum` (`untagged_enum.rs`) | try each variant's decoder in declaration order | Small; decode-order semantics must match exactly (first success wins). |

Each derive's differential fixture is cheap to add to the ported-nif corpus
(one round-trip NIF per derive, compared as ETF bytes), and that coverage is
what makes "matches Rustler" a checked claim rather than an intention.

## 7. Resources: `Resource` and `ResourceArc`

Class: **10x / design-pass**. Effort: the largest bounded item left --
a design pass plus multi-week implementation.

Rustler's model (`src/resource/traits.rs`, `arc.rs`, `registration.rs`;
`#[resource_impl]` in `rustler_codegen/src/resource_impl.rs`):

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

DREAM already owns the substrate: `dreamvm-resources` has `Resource<T>` /
`ResourceRef` with the identical `Send + Sync + 'static` bound (blanket
`ResourceState`), a registry with live-instance accounting
(`dreamvm:resource_info`), owner-down hooks (`OwnerDownHook`,
`OnOwnerDown`), and term-level resource references
(`crates/dreamvm-resources/src/resource.rs`, `dreamvm-term`'s `ResourceRef`).
ADR 0025 made `Resource<T>` part of the native-boundary spine. So the shim
work is a facade, not a runtime: `ResourceArc<T>` over DREAM's
`Resource<T>`/`ResourceRef`, with codec impls riding the section 5 bridge.

What forces the design pass:

- **Registration without a load callback.** Rustler registers types inside
  `load` with an env; DREAM has no load moment for compiled-in code. The shim
  needs link-time registration (the `inventory` pattern `init!` already uses),
  and `#[resource_impl]`'s `register`/`name` attributes must be accepted and
  re-interpreted.
- **Lifecycle mapping.** `Drop`-based cleanup maps directly. Env-taking
  `destructor` and `down` need a defined execution context (which thread, what
  env capabilities) -- `down` should map onto DREAM's owner-down hook
  machinery, but Rustler's monitor tokens are per-`ResourceArc::monitor` calls
  and DREAM's owner model is registration-shaped; reconciling the two is the
  core semantic decision.
- **Identity across copies.** A resource term sent between processes must keep
  referring to the same allocation with correct refcounting, matching what
  Erlang observes on stock BEAM; DREAM's `ResourceRef` cloning model needs a
  verified 1:1 story here.
- `make_binary` (binary aliasing a resource allocation) is likely out of the
  first slice; it is rare and separable.

Scope-doc note: `docs/crates/dreamvm-rustler-shim.md` currently lists
resources as a non-goal citing ADR 0025. ADR 0025 itself declines the C ABI,
not resources -- resources-in-the-shim were scoped out by the 2026-07-18
profile decision. Reviving them is therefore a scope-doc update backed by this
design pass, not an ADR supersession.

Value: high -- resources are the second pillar of real Rustler usage (any
crate holding native state: database handles, tokenizers, parsers), and the
largest population of crates the shim cannot currently compile.

## 8. `OwnedEnv` and arbitrary-thread send

Class: **10x / design-pass** -- and the one item where "documented decline"
is a live outcome. Effort: design pass first; implementation on the order of a
week if accepted.

Rustler's `OwnedEnv` (`src/env.rs`) is a process-independent term workspace:
`OwnedEnv::new().run(|env| ...)` builds terms outside any call,
`send_and_clear(pid, f)` sends from a non-VM thread (and *panics* on a
VM-managed thread), and `save`/`SavedTerm` moves a term across `run` calls and
threads with generation checks. The dominant real-world use is a worker thread
streaming progress messages back to a BEAM process.

ADR 0025 point 6 named exactly this -- process-independent environments and
`enif_send` from arbitrary threads -- as C-BEAM env semantics the Rust-native
boundary deliberately does not reproduce. DREAM's sanctioned equivalents live
in the SDK: host-side sends go through `Node`/`ProcessHandle`
(`dreamvm-native`), and term caching across contexts is `OffHeapTerm::detach`
(the shim-visible analogue of `SavedTerm`). The pieces a shim `OwnedEnv` would
need:

- **A VM-binding decision.** Rustler assumes one global VM per OS process; a
  bare `OwnedEnv::new()` has no handle. DREAM supports multiple `Vm`s per
  process, and pids are per-VM. A shim `OwnedEnv` needs a process-global "the
  VM" binding (defensible for the shim's dual-run use case, which is
  single-VM by construction) -- but that is a real trust/ownership decision to
  write down, not a default to assume.
- **Off-thread term construction.** DREAM term building allocates through the
  ambient arena (ADR 0028), installed on native callbacks and scheduler
  threads; whether an arbitrary user-spawned thread can construct terms today
  is unverified and must be established before this item is sized further.
- **Send ingress from a handle-less context**, i.e. routing to the bound VM's
  ingress without a `Node` in scope.

`save`/`SavedTerm` and `run` are mechanical once construction and binding are
settled. If the design pass concludes the global-VM binding is wrong to offer,
the honest outcome is a documented decline with the `Node`-based recipe as the
ported alternative -- source change required, guide provided.

Value: medium-high (async-flavored NIF crates), but strictly behind sections
5-7 in unlock order.

## 9. The C `erl_nif` ABI

Class: **non-goal** (ADR 0025, decision point 2: "permanently out of scope").

DREAM loads no shared objects. The shim's entire premise is the opposite
mechanism: the NIF functions are `#[bif]`s compiled into the executable, and
the module-keyed interception answers `load_nif` precisely *because* there is
no `.so` and nothing to version-range against an external ABI. Binary
`erl_nif` compatibility would require an Eterm-emulation arena and ~90
`enif_*` shims coupled to term-representation internals (ADR 0025's rejected
alternative A) -- serving a population the curated re-authoring strategy and
this shim already address at the source level. ADR 0025 point 3 keeps one
bounded escape hatch: a *curated* `.so` shim behind its own future ADR, only
if a concrete consumer arrives whose NIF demonstrably cannot be re-authored.
Nothing in the Rustler-shim track changes that calculus, because a Rustler
crate by definition has Rust source.

## Suggested sequencing

The dependency structure is: the section 5 bridge unlocks the derives
(section 6), the faithful `Error::Term` tail of section 2, and the codec face
of resources (section 7); resources are otherwise independent and large;
`OwnedEnv` (section 8) is independent but needs its own binding decision.

1. **Reachable batch** (sections 1-4): `Atom`/`atoms!`, faithful
   `Error::Atom`, the dirty-body token wrapper, and the leaf types. Each slice
   extends the ported-nif dual-run corpus. This widens the set of unmodified
   crates that compile *now*, cheaply, and none of it prejudices the bridge
   design.
2. **The bridge design pass** (section 5): one short design doc deciding (a)
   the `Term<'a>` brand, (b) the `Env` lowering, (c) the macro-level
   conversion seam. This is the decision that everything high-value hangs on;
   implement after deciding, not while.
3. **Derives** (section 6), in the table's order -- `NifMap`/`NifTuple` first
   as the template-provers, `NifTaggedEnum` last. This is where the adoption
   payoff concentrates: with derives, the common "structs in, structs out"
   Rustler crate runs unmodified.
4. **Faithful `Error::Term`** falls out of the bridge; land it with the
   derives' fixture wave.
5. **Resources** (section 7): design pass, then the facade. Can start in
   parallel with 3 once the bridge design (not implementation) is settled,
   since its codec face consumes the bridge's decisions.
6. **`OwnedEnv`** (section 8) last: smallest unlock per design-risk, and its
   decline path needs the rest of the surface in place to make the ported
   alternative a fair trade.

The C ABI stays where ADR 0025 put it.
