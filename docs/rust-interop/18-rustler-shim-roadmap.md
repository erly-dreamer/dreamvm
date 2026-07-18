# Rustler shim: roadmap for the remaining surface

This document maps the rest of the Rustler compatibility surface against what
the `rustler`-named drop-in shim already delivers. It is the detailed completion
ledger and design sequence for the high-level Rustler 0.37 surface; the
[crate scope](../crates/dreamvm-rustler-shim.md) remains the authority on what
exists today.

Authorities: the shim's scope doc
(`docs/crates/dreamvm-rustler-shim.md`), the BIF-authoring decision
(`docs/design/bif-authoring-ergonomics.md`, 2026-07-18) that made Rustler
compatibility a prioritized on-ramp,
and ADR 0025, which fixed the Rust-native boundary as the spine and put the C
`erl_nif` ABI permanently out of scope. ADR 0025's original point 6 ("rustler
compatibility is a migration guide, not an API shim") was revisited by the
2026-07-18 decision on adoption grounds; the shim is that revisit. Completion
now includes resources and the rest of the high-level surface up to the
permanent `OwnedEnv` and raw-C boundaries below.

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
| `#[nif]` / `init!` lowering to `#[bif]` | landed | final `name` wins, then the exported name is validated as non-control ASCII exactly as in Rustler 0.37; `crates/dreamvm-rustler-macros/src/lib.rs` |
| Module-keyed `load_nif` interception | landed | `crates/dreamvm-code-server/src/nif_interception.rs` (`ModuleNifInterception`, `module_has_native_bifs`) |
| DREAM-codec profile: primitives, `String`, `Vec<T>`, tuples, i128/u128, `bool`, `()` | landed | pass-through to `dreamvm-nif`'s `Encode`/`Decode`; this is not yet a claim that Rustler-local codec semantics are complete |
| `Binary<'a>` (zero-copy), `OwnedBinary` | landed | shim wrappers over `dreamvm-nif` `DecodeRef` / `Bytes` |
| Fallibility: `NifResult<T>`, 5-variant `Error`, `From<Error> for Exception`, `#[bif]` `.into()` error arm | partial | raise variants and `Error::Atom` are faithful; `Error::Term` waits on the codec bridge |
| Dirty scheduling: `Normal`/`DirtyCpu`/`DirtyIo`, unchanged body, fallible-return composition | landed | final option wins; dirty token synthesis preserves run-to-completion semantics; same-source ETF differential covers success, returned atom, and raised error |
| Dual-run ETF differential | landed | `examples/ported-nif/`, `cargo xtask check-ported-nif` |

## Classes

Each remaining item carries one class:

- **reachable** -- bounded work; buildable when wanted, no open design
  question.
- **10x / design-pass** -- needs a real design decision first; implementing
  without the decision produces a half-baked abstraction.
- **non-goal** -- declined by ADR or recorded decision; a revival needs a new
  trigger, not a bigger backlog entry.

These are interim planning classes. Per
[scope and completeness](../stewardship/scope-and-completeness.md), shim
completion leaves no item classified merely as a design pass. Every public
Rustler 0.37 item ends as supported under the same-source differential,
supported with a source-verified caveat for behavior Rustler leaves
unspecified, or permanently declined with a compile-time rejection and a
migration recipe. No callback, feature, or option may be silently ignored.

Items are ordered by dependency and value. The existing `ported-nif` corpus and
compatibility matrix expand with each slice; they are not replaced by a second
ledger.

## 1. `Atom` and the `atoms!` macro

Class: **partially landed**; the env-taking constructors and exact `Copy` term
handle relationships remain gated on section 5.

Rustler's `Atom` (rustler `src/types/atom.rs`) is a copyable atom handle with
`Atom::from_str(env, s)` / `Atom::from_bytes(env, bytes)` constructors,
`Encoder`/`Decoder` impls, and `PartialEq<Term>`. The workhorse is the
`atoms!` macro (same file): it generates `OnceLock`-cached functions returning
`Atom`s, initializing all siblings on first call inside a throwaway
`OwnedEnv::new().run(...)`. Nearly every real Rustler crate uses
`rustler::atoms! { ok, error, ... }` for its return vocabulary.

DREAM's shipped mapping is *simpler* than Rustler's: atom identity is
`erly_symbols::Atom`, which is env-free, and `dreamvm-nif` already ships
`Encode`/`Decode` for it (`crates/dreamvm-nif/src/lib.rs`). The shim's
`Error::From` impl already builds atoms this way. The macro is expanded by the
shim itself on DREAM builds (unmodified source calls `rustler::atoms!`, and
`[patch]` makes that the shim's `atoms!`), so the shim's `macro_rules!` can
expand to env-free `erly_symbols::Atom` interning with the same `OnceLock`
shape -- no `OwnedEnv` needed. A shim `Atom` newtype over `erly_symbols::Atom`
with DREAM `Encode`/`Decode` now lets atom-typed NIF args and returns flow
through `#[bif]` unchanged.

The constructor forms taking an `Env` parameter (`Atom::from_str(env, s)`)
need the real call-scoped `Env` and call-arena term model from section 5. Do not
add a decorative unit environment that carries no actual call context.

## 2. Faithful `Error::Atom` return

Class: **partially landed**. `Error::Atom` is differentially covered;
`Error::Term` remains gated on section 5.

Ground truth from rustler `src/error.rs` (`NifReturnable::into_returned`): the
two return-shaped variants are genuine *returns*, not raises --

- `Error::Atom(s)` makes the NIF return the **bare atom** (`NifReturned::Term`
  of the encoded atom). Note: the `Debug` impl in the same file prints it as
  `{error, s}`, which is misleading; the returned value is the atom alone.
- `Error::Term(t)` makes the NIF return the tuple `{error, t}`.

The `#[nif]` lowering now matches a `NifResult<T>` before `#[bif]` sees it:
`Ok(v)` encodes `v`, `Err(Error::Atom(s))` returns the bare atom, and the raise
variants flow through the exception arm. A direct `From<Error> for Exception`
still maps a return-shaped error to a loud, self-labelled raise rather than
silently changing it; shim-lowered NIFs take the faithful fold.

`Error::Term(Box<dyn Encoder>)` is the same match arm, but the payload is an
arbitrary `T: Encoder` -- Rustler's env-threaded trait. Faithful support for it
is therefore **coupled to the section 5 bridge** and inherits that class. Until
then the shim's `Box<dyn dreamvm_nif::Encode>` variant covers values built from
the already-supported codec types.

## 3. Dirty NIFs: compose scheduling and fallibility

Class: **landed** for `Normal` / `DirtyCpu` / `DirtyIo`, including fallible
returns and Rustler's last-option-wins parsing. Retrofitting cooperative
cancellation into an unmodified body is a permanent non-goal.

Rustler's dirty support is a scheduling flag only: `SchedulerFlags::DirtyCpu /
DirtyIo` (rustler `src/schedule.rs`) passed via `#[nif(schedule = "DirtyCpu")]`
(`rustler_codegen src/nif.rs`). The NIF body is an ordinary function; BEAM
dirty NIFs run to completion and are not cancellable.

The shim resolves repeated options with Rustler's last-value-wins behavior. A
final `Normal` stays on the scheduler; final `DirtyCpu`/`DirtyIo` values map to
`#[bif(schedule = "dirty_cpu"/"dirty_io")]`. DREAM's dirty `#[bif]` contract
differs in the body: it takes owned arguments plus a **trailing `token:
CancelToken` parameter** (`dreamvm-bif-macro`'s documented dirty contract).
The `#[nif]` lowering synthesizes an outer function that accepts and ignores
the token, then calls the user's body unchanged. Ignoring the token is not a
cheat -- it reproduces stock-BEAM semantics exactly (a dirty NIF whose caller
dies still runs to completion; the result is discarded), so the dual-run
contract holds. What it costs is DREAM's own cancellation lever for these
particular BIFs, which native-authored dirty `#[bif]`s keep.

The macro applies the faithful return fold for the final scheduler class before
adding the dirty-only token. The same-source differential corpus covers dirty
success, a returned `Error::Atom`, and a raised `Error::RaiseAtom` through both
stock Rustler and DREAM's shim; the hand-written DREAM port is the third oracle
leg.

Attribution note for precision: the shim scope doc and the 2026-07-18 decision
record "dirty-cancellation semantics" as a non-goal citing ADR 0025. ADR
0025's own text does not name cancellation; what it fixes is the Rust-native
boundary itself. Read the recorded non-goal as: *retrofitting cancellation
into unmodified Rustler bodies* is out -- a body that does not know about the
token cannot be given cancellation points. The compile-gap fix above does not
touch that.

## 4. The rest of the leaf-type surface

Class: **mixed** per row. The table names landed leaves and the remaining
bridge- or design-gated tails.

| Rustler API (0.37.0 source) | DREAM substrate | Read |
| --- | --- | --- |
| `LocalPid` (`src/types/local_pid.rs`) | `erly_symbols::Pid` has `Encode`/`Decode` in `dreamvm-nif` | Codec newtype landed; `Copy`, `is_alive(env)`, and `Env::whereis_pid` remain with section 5. |
| `Reference<'a>` (`src/types/reference.rs`, a `Term` wrapper; `Env::make_ref`) | `erly_symbols::Ref` has `Encode`/`Decode` in `dreamvm-nif` | Codec newtype landed; the lifetime/`Copy` handle and `make_ref` remain with section 5. |
| `MapIterator` (`src/types/map.rs`; double-ended, paired forward/reverse cursors) | `dreamvm-nif` walks both map reprs internally (`walk_map_pairs` over sorted-map and HAMT views) | Mechanically small once a public pair-cursor exists. **Caveat:** iteration *order* is observable, and DREAM's map ordering does not match C BEAM's on all inputs (DREAM orders map keys canonically; OTP's flatmap order follows atom-table index). A crate that folds a map into an order-sensitive result can legitimately diverge across the dual run. Document it loudly with the type. |
| `Binary::make_subbinary` (`src/types/binary.rs`) | shim `Binary<'a>` is `&[u8]` | Landed as a zero-copy subslice. |
| `OwnedBinary` mutation: `as_mut_slice`, `realloc`, `realloc_or_copy` (`src/types/binary.rs`) | shim-owned growable buffer, encoded through `dreamvm_nif::Bytes` | Landed. |
| `NewBinary<'a>` (`src/types/binary.rs`; write-in-place then freeze) | same | Small; on DREAM it is a builder over owned bytes. |
| `Term::decode_as_binary` / `Binary::from_iolist` (`src/term.rs`, `src/types/binary.rs`) | DREAM's iolist flattening lives in the BIF layer | Medium-small: expose a flatten seam to the shim. |
| `BigInt` (`src/types/big_int.rs`, `big_integer` feature) | `Term::bigint`; `num_bigint` is already in-tree (`dreamvm-nif` uses it for u64/i128 encoding) | Landed. |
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

The prior owned phantom-`Term` proposal is superseded. DREAM's owning `Term`
has clone/drop behavior and cannot preserve Rustler's `Copy` handle contract by
adding a decorative lifetime. The selected direction is a safe, append-only,
call-scoped arena: it owns every incoming or constructed DREAM term, while the
shim's invariant `Term<'call>` is a copyable handle into stable arena storage.
Construction, argument decode, the user body, return/error encoding, and final
promotion execute under one higher-ranked call lifetime. The promoted result
is lifetime-independent, so safe Rust prevents `Env<'call>`, `Term<'call>`,
`Binary<'call>`, or a decoder borrow from escaping arena destruction.

The implementation still owes proofs for stable handles while the arena grows,
zero-copy input backing, panic cleanup, final-result ownership, and the dirty
lane's thread movement and `Send`/`Sync` posture. This roadmap deliberately
does not promise a chunk size, pointer layout, or unsafe implementation. The
safe representation must be proven before the public types ship.

Three connected decisions remain:

**(a) The `Term<'call>` handle and call arena.** Source compatibility needs the
shim's `Term` to take a lifetime parameter and remain `Copy`. All term-producing
APIs must root their result in the same arena, and final promotion must retain
the returned term without retaining the call context. Borrowing decoders such
as `Binary<'call>` must continue to alias the incoming call-slot backing rather
than cloning every input merely to simplify the implementation.

**(b) `Env` and its verbs.** The first bounded increment has landed independently
of (a): `#[nif]` recognizes `Env` only in the first Rust parameter, excludes it
from BEAM arity, and supplies an invariant-lifetime call capability for
`schedule::consume_timeslice`. Normal calls charge the live `EnvOps`; dirty
calls construct a no-op capability inside their worker. This handle owns no
term arena and exposes no other verb.

With (a) settled, that `Env<'call>` becomes the broader call-context handle
carrying whatever call-scoped capability the remaining verbs need. Rustler's `Env`
surface (`src/env.rs`) is small: `error_tuple`, `send`, `whereis_pid`,
`binary_to_term`, `make_ref` (via `Reference`), plus being the token `Encoder`
demands. `error_tuple` and encode support need no VM access at all;
`send`/`whereis_pid`/`make_ref` map onto DREAM's call-scoped `EnvOps` (the
`#[bif]` `wants_env` seam). The decision is how the `#[nif]` lowering supplies
it. The first-parameter detection and normal `wants_env` lowering are now
proven; extending the handle must preserve that call-only boundary.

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
rather than a patch. Rustler-specific coercions, errors, and wire semantics
stay in these shim-local traits and glue. The ordinary
[`dreamvm-nif` codec](../crates/dreamvm-nif.md) remains DREAM's native SDK
contract; generally useful low-level term cursors may be added there, but it is
not globally changed to emulate Rustler.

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

DREAM owns useful pieces: `dreamvm-resources` has typed state, a registry with
live-instance accounting (`dreamvm:resource_info`), owner-close hooks, and
term-level resource references. ADR 0025 made resources part of the
native-boundary spine. Those pieces do not make the shim a mechanical facade,
however. The current mutex/close-oriented `Resource<T>` does not expose
Rustler's immutable borrowed `&T` / `Deref<T>` model, and its single-owner
close cleanup is not Rustler's per-resource process monitoring. The design may
reuse registry and accounting seams, but it needs a faithful erased resource
identity rather than claiming the existing lifecycle already matches.

What forces the design pass:

- **Transactional registration and load.** Rustler's generated `init!`
  registers the module's collected resource types before invoking its optional
  load callback. DREAM must use link-time inventory only as the declaration
  source, filtered by the `init!` module; one statically linked crate must not
  register another crate's types. Each VM/module-generation load attempt stages
  resource types and loaded-generation state, invokes the callback exactly
  once with an initialization-kind `Env` and load info, commits on `true`, and
  aborts on `false` or panic. Aborted state may be retried and must not mutate
  the already-built process-global BIF inventory or an earlier committed
  generation. This follows the candidate-token discipline in
  [ADR 0034](../decisions/0034-scheduler-owned-code-load-transactions.md) and
  the [code-server scope](../crates/dreamvm-code-server.md). It also permits a
  zero-function, resource-only `init!` without making a bare empty registration
  succeed.
- **Lifecycle mapping.** `Drop`-based cleanup maps directly. Env-taking
  `destructor` and `down` need a defined execution context (which thread, what
  env capabilities) and a panic boundary. Rustler monitor tokens are per
  `ResourceArc::monitor` call: one resource may monitor multiple arbitrary
  target PIDs, each may be independently demonitored, and target death calls
  `down` without closing or destroying the resource. This requires a separate
  per-resource monitor mechanism; it must not be mapped onto DREAM's
  single-owner cleanup-before-close hook.
- **Identity across copies.** A resource term sent between processes must keep
  referring to the same allocation with correct refcounting, matching what
  Erlang observes on stock BEAM, and the payload must be dropped exactly once
  after the final Rust or BEAM handle.
- **Resource binaries.** `make_binary` may be sequenced separately, but shim
  completion requires a lifetime proof that the aliased binary keeps the
  resource allocation alive. Rarity is not a permanent-boundary reason.

Resources are required completion work. This is an amendment to the earlier
common-profile scope, not an exception to ADR 0025: that ADR's point 1 already
places resources in the Rust-native spine.

Value: high -- resources are the second pillar of real Rustler usage (any
crate holding native state: database handles, tokenizers, parsers), and the
largest population of crates the shim cannot currently compile.

## 8. `OwnedEnv` and arbitrary-thread send

Class: **non-goal** for the exact Rustler API and ownership semantics.

Rustler's `OwnedEnv` (`src/env.rs`) is a process-independent term workspace:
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
with it.

The migration is a source change with explicit ownership: host-side sends go
through `Node` / `ProcessHandle`, and values retained across contexts use
`OffHeapTerm::detach`. Exact `SavedTerm` APIs tied to `OwnedEnv` are declined;
detached terms and explicit-handle off-thread work are not. The compatibility
matrix must pin the compile-time rejection and this recipe.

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
of resources (section 7). Transactional load/resource work is otherwise a
separate large track. `OwnedEnv` is a certification and migration item, not an
implementation step.

1. **Immediate correctness and census (landed):** dirty scheduling composes
   with the fallible-return fold, the public macro grammar rejects unsupported
   options instead of swallowing them, and the Rustler 0.37 matrix and
   same-source oracle cover the resulting behavior.
2. **The safe call arena and codec bridge** (section 5): prove the copyable
   `Term<'call>` handle, `Env` lowering, lifetime-independent promotion, and
   shim-local conversion seam before exposing them.
3. **Derives** (section 6), in the table's order -- `NifMap`/`NifTuple` first
   as the template-provers, `NifTaggedEnum` last. This is where the adoption
   payoff concentrates: with derives, the common "structs in, structs out"
   Rustler crate runs unmodified.
4. **Faithful `Error::Term`** falls out of the bridge; land it with the
   derives' fixture wave.
5. **Transactional load and resources** (section 7): design and land the
   per-attempt transaction plus faithful identity, lifecycle, monitor, and
   callback semantics. Its codec face consumes section 5.
6. **Certification:** every matrix row reaches a terminal classification.
   Compile-reject the `OwnedEnv` family with the section 8 migration, and keep
   the same-source stock-BEAM/DREAM oracle as the support proof.

The C ABI stays where ADR 0025 put it.
