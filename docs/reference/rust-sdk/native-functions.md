# Write Rust functions that BEAM code can call

`#[bif]` and the Rustler shim let BEAM code call Rust functions linked into
the application executable. The runtime provides scoped value and resource
codecs, destination-owned results, and panic containment. Rustler wrappers
activate their callbacks through `load_nif/2` for each loaded module version.
Runtime-installed Rust process factories are a separate path. Use DREAM-native
for new DREAM-specific code. Choose
Rustler compatibility when keeping the source runnable on standard Erlang/OTP
is a concrete requirement.

The available authoring boundary is a synchronous lexical `NativeCall` callback
or a supported Rustler normal/dirty callback. Process-aware `#[bif]` callbacks
can select `ProcessBifContext::apply` for an MFA or `apply_fun` for an owned
local or external fun, with owned arguments and a one-shot completion recipe. The child uses the same pid, dictionary, and resident
mailbox, and the runtime restores the caller before running the continuation.
A callback selects at most one process operation. The low-level
`ProcessBifContext::select_dist_spawn_abandon` selects abandonment for the
current process. After selecting it, the callback must immediately return the
atom `true` without retained result pins. The runtime replaces that placeholder
with the actual abandonment boolean when the operation settles. A callback
cannot retain a process heap borrow across a suspension. See
[owned callback calls](../../guides/native-functions.md#call-beam-from-a-process-aware-function).

| Door | Start here when | Rust dependency |
| --- | --- | --- |
| DREAM-native | You control the Rust source and want DREAM's scoped call context and explicit process APIs | `dreamvm-native` |
| Rustler compatibility | A high-level Rustler 0.37.4 crate must keep the same source on standard Erlang/OTP and stays within DREAM's supported shim subset | `rustler`, patched during `dreamvm build` |

The assembly model links native crates into the application executable; DREAM
does not dynamically load their `.so`.

If you have not written native Rust for DREAM before, start with
[Call Rust from BEAM code](../../guides/calling-rust-from-beam.md): it covers the
function-versus-process choice, how Rust reaches the running system, and what
BEAM callers see, before this page's authoring detail.

If you are deciding between the doors rather than implementing one already,
start with [Rustler or DREAM-native?](../../guides/rustler-vs-native.md) for the
one-minute rule, runtime guarantees, trust boundary, and migration steps.

## Current examples and evidence

[Embedded rules](../../../examples/embedded-rules/) links a lexical `#[bif]`
fee helper into a standalone executable. Its loaded Erlang module calls that
helper while Async and Thread callers retain their pid, mailbox and dictionary
across process-owned apply. Start there for the DREAM-native function path.

The [ported-NIF example](../../../examples/ported-nif/) uses the same Elixir
wrapper and Rustler source for stock OTP and an assembled DREAM executable.
Build it through the ordinary application workflow, then compare its value,
resource-lifecycle, and custom-tracer probes with stock OTP:

```bash
cargo run -p dreamvm-cli -- build --manifest examples/ported-nif/dream.build.toml
cargo xtask check-rustler-oracle --dream-executable examples/ported-nif/dreamvm
```

This example's manifest uses pinned host Mix to compile its BEAM modules.
The comparison executes those modules and their linked callbacks on the
assembled DREAM runtime. The command without `--dream-executable` checks only
the stock oracle. The external linked-Rustler consumer loads a committed BEAM
wrapper through
the public VM builder and checks normal callbacks, exceptions, dirty CPU and
I/O resource calls, repeated-load rejection, and independent VM activation.
Selected `dreamvm-nif` tests cover typed resource encoding and decoding, and
`dreamvm-test` runs a real BEAM resource echo fixture to check exact owner
identity. See the
[Rust boundary evidence](acceptance.md#rust-boundary-evidence) for the active
integration scope.

Existing Rustler resources can keep their normal- and dirty-call `ResourceArc`
allocation, owned and borrowed arguments, and opaque BEAM handles. Start with
[Using Rustler resources](rustler-resources.md) for the smallest complete
example, ownership model, dirty scheduling guidance, and current callback
limits.

Existing Serde models can use Rustler's feature-gated `SerdeTerm<T>` wrapper or
the fallible `rustler::serde::{from_term, to_term}` functions. See
[Using Serde in a Rustler-compatible NIF](rustler-serde.md) for the term
shapes, borrowed-value lifetime, atom policy, and dirty-call boundary.

## Door A: write a DREAM-native function

A native crate depends on `dreamvm-native`. DREAM calls a runtime-implemented
BEAM function a BIF, or built-in function. A declaration receives a scoped
argument cohort and result capability:

```rust
use dreamvm_native::bif::{bif, bif_module, BifArgs, NativeCall, NativeOutcome};

bif_module!("native_math");

#[bif(arity = 0)]
fn always_true<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    call.return_bool(args, true)
        .expect("the result fits in the current process")
}
```

Declare `arity` explicitly. It describes BEAM arguments, not the Rust callback
parameters. `name` defaults to the Rust function name, and `cost` defaults to
one reduction. `bif_module!` supplies the BEAM module name for declarations in
its Rust module.

`BifArgs` lends the call's values for lexical projection. `NativeCall` stages
the return value or a typed `ExceptionSpec`, preserving the destination's
ownership. The argument cohort and result capability cannot be retained as a
process heap borrow after the callback returns.

Link registrations through the application's native crate manifest. When
keeping an existing NIF wrapper, declare its exact generated `*_BIF` function
set with `register_nif_interception!`; the VM validates the module and native
crate owner. See [Building a mixed
application](assembly.md#link-native-rust-crates) for crate entries.

Application messaging protocols and typed services use `Encode` and `Decode`
derives. These stage destination-owned encoding recipes and bounded owned
decoding; they are separate from the lexical BIF signature. See [Terms and the
codec](terms-and-codec.md).

### Keep synchronous work bounded

The callback runs on a scheduler thread. It must not block or wait for another
process. DREAM-native dirty BIF registration is unavailable; use an async or
thread process when work needs blocking or offloaded execution, and a fiber
for cooperative scheduler operations. See [Environment and
suspension](env-and-suspend.md) for these boundaries.

## Door B: keep supported Rustler source

Rustler calls a native function a NIF. For a high-level Rustler 0.37.4 crate, set
`rustler_shim = true` on its native crate entry:

```toml
[runtime]
profile = "elixir"

[[beam_projects]]
kind = "mix"

[native]
crates = [
  { name = "ported-nif-rustler", path = "native/rustler", rustler_shim = true },
]
```

The generated Cargo project patches that crate's `rustler` dependency to
DREAM's shim. Rustler's call-scoped `Env` keeps its 0.37.4 API; it does not
expose DREAM-native `apply` or `apply_fun`. Use the separate
[process-aware callback API](../../guides/native-functions.md#call-beam-from-a-process-aware-function)
when Rust must select an owned BEAM call and resume afterward.

Source inside the supported subset keeps its Rustler declarations:

```rust
use rustler::Binary;

#[rustler::nif]
fn checksum(binary: Binary<'_>) -> u64 {
    binary.iter().fold(0_u64, |sum, byte| {
        sum.wrapping_mul(33).wrapping_add(u64::from(*byte))
    })
}

#[rustler::nif]
fn echo_term(term: rustler::Term<'_>) -> rustler::Term<'_> {
    let env = term.get_env();
    term.in_env(env)
}

struct UserId(i64);

impl rustler::Encoder for UserId {
    fn encode<'a>(&self, env: rustler::Env<'a>) -> rustler::Term<'a> {
        rustler::Encoder::encode(&self.0, env)
    }
}

impl<'a> rustler::Decoder<'a> for UserId {
    fn decode(term: rustler::Term<'a>) -> rustler::NifResult<Self> {
        Ok(Self(term.decode()?))
    }
}

#[rustler::nif]
fn next_user(value: UserId) -> UserId {
    UserId(value.0 + 1)
}

rustler::init!("Elixir.PortedNif.Native");
```

The destination lifetime of `Term::in_env` and `Reference::in_env` is generic,
so reusable Rustler helpers with separate source and destination lifetime
parameters compile unchanged. DREAM creates one environment for each supported
NIF or resource callback. Both handles must identify that same callback arena;
passing an environment from another callback panics before the term is used.
Rustler reaches its distinct-environment copy branch through `OwnedEnv`, which
is not available on DREAM because it has no explicit VM owner. Retain work
across calls with DREAM-native owned terms and an explicit `Node` or
`ProcessHandle`.

The Rustler crate and its Cargo dependencies are trusted in-process host code,
just like DREAM-native Rust. The shim supplies checked call-scoped values,
generation-scoped resources, and panic-to-BEAM-error boundaries; it is not a
sandbox for hostile native code, unsafe code, FFI faults, `abort`, or memory
corruption. Use a separate OS process when those failures must be isolated from
the VM.

### Let the wrapper load once per module version

An `on_load` hook can load a distinct dependency through ordinary `code:*`
calls. That dependency becomes callable while the hook's own module remains
unpublished. The outer load completes after its hook returns successfully;
a failed hook preserves the previous module version. Terminating the requester
does not cancel an already running hook's eventual publication.

An ordinary Rustler wrapper marks a small BEAM function as `on_load`. That
function calls `erlang:load_nif/2` directly from the wrapper module. Keep that
wrapper unchanged: on DREAM, `init!` links the Rust functions into the
executable and the direct call activates them for that exact module version.
There is no shared library to deploy.

The loaded state belongs to the VM, not to the host process. Starting two DREAM
VMs in one Rust program loads the registration independently in each VM. Within
one VM it follows BEAM code versions:

- the first direct call from a pending or current version returns `ok`;
- a second call from the same version returns `{error, {reload, Text}}`;
- a replacement of an already-loaded version returns
  `{error, {upgrade, Text}}`, because the supported Rustler 0.37.4 entry has no
  upgrade callback;
- a call from old code returns `{error, {old_code, Text}}`; and
- calling through `apply/3` returns `{error, {bad_lib, Text}}`, because OTP
  requires `load_nif/2` to be a direct call from its own module.

`Text` is a BEAM string intended for people; match on the reason atom. Failed
`on_load` candidates do not change the previous version, and delete, rollback,
and purge carry or remove the registration with the same code generation.

Linking the registration does not activate it early. DREAM requires the exact
declaring Rust crate, BEAM module, and VM generation to have completed its load
transaction before a call can enter the Rust body. A local call uses its exact
current or retained-old generation. A fully-qualified call or named external
fun always uses committed current code, even when old code initiated it. An
uncommitted, vetoed, foreign-VM, or same-named replacement generation cannot
borrow another generation's activation; an intercepted NIF stub raises
`error:nif_not_loaded` without running its decoder or body.

The crate may instead own only resource declarations or a load callback. A bare
empty `init!` remains unsupported because it gives DREAM no compiled native
surface to activate.

### Ask whether this Rustler callback is scheduler-managed

Rustler code that adjusts behavior by callback context can keep the standalone
query unchanged:

```rust
#[rustler::nif]
fn managed_callback() -> bool {
    rustler::thread::is_scheduler_thread()
}
```

It returns `true` in a normal NIF, a `DirtyCpu` or `DirtyIo` worker body, and
the optional `init!(..., load = callback)` callback. It returns `false` on an
unmanaged Rust thread and when a generated shim is called directly outside a
live scheduler slot. DREAM marks only the Rustler callback boundary, not the
whole scheduler loop, and nesting or panic unwinding restores the previous
state.

This query does not grant an `Env`, atom admission, process access, or another
dirty capability. Rustler's `thread::spawn`, `JobSpawner`, and `ThreadSpawner`
remain unavailable because they depend on the declined handleless `OwnedEnv`
send model. Resource destructors also return `true`: DREAM runs them as
scheduler auxiliary work. Resource `down` callbacks use the same marker and a
fresh no-caller environment.

### Register resource types during module load

Use Rustler's normal resource declarations when a crate needs to establish its
types before its NIFs run:

```rust
struct CacheEntry;

#[rustler::resource_impl(name = "cache-entry")]
impl rustler::Resource for CacheEntry {}

struct ManualEntry;

#[rustler::resource_impl(register = false)]
impl rustler::Resource for ManualEntry {}

fn load(env: rustler::Env<'_>, load_info: rustler::Term<'_>) -> bool {
    let enabled: bool = match load_info.decode() {
        Ok(enabled) => enabled,
        Err(_) => return false,
    };
    !enabled || env.register::<ManualEntry>().is_ok()
}

rustler::init!("Elixir.MyApp.Native", load = load);
```

The BEAM wrapper chooses `load_info`; it is the exact second argument passed to
`erlang:load_nif/2`. DREAM stages automatic `#[resource_impl]` declarations
first, then runs the optional callback outside the code-server lock. The module
generation commits only when automatic inventory succeeds and the callback
returns `true`. Callback `false` or panic, an automatic registration conflict,
or an automatic inventory that reaches the per-generation limit of 1,024
resource names rolls back the staged resource registration and makes
`load_nif/2` return a load error. Sends performed before a callback returns
`false` or panics remain visible. A rejected `on_load` candidate leaves the
committed BEAM fallback usable, and a later valid load can retry registration.
Exact repeated registration of the same Rust type and name is
idempotent; a different Rust type claiming that name is an error. As described
below, a manual registration error is catchable, so callback code may still
choose to commit other successfully staged types.

The callback-presence constants are authoritative. A true
`IMPLEMENTS_DESTRUCTOR` installs the custom destructor, and a true
`IMPLEMENTS_DOWN` enables independent resource monitors and process-down
callbacks. An explicit false constant overrides the corresponding method, as
it does in Rustler's generated implementation. Custom callbacks and ordinary
Rust `Drop` run as bounded scheduler-owned auxiliary work with a fresh
no-caller environment; they never borrow the dying process or a process table.
Callback panics are contained at the native boundary.

Normal and dirty NIFs may construct and return `ResourceArc<T>`, accept owned
`ResourceArc<T>` or borrowed `&T` arguments, and inspect a checked borrow with
`Term::try_get_resource`. See [Using Rustler resources](rustler-resources.md)
for the complete example and ownership model. Do not allocate a `ResourceArc`
during this callback: Rustler's constructor reaches `enif_alloc_resource`,
for which ERTS has an internal checked-build assertion saying "not allowed in
load/upgrade" and no defined supported behavior. Rustler 0.37 exposes no
upgrade callback. DREAM contains the constructor panic and records the attempt
as a sticky initialization violation, so catching it cannot make DREAM's load
commit; the load is vetoed and no candidate types are published. A callback may
use the exact `load_info`, `Env::register`, caller/local-pid inspection, atom
creation and lookup, `Env::whereis_pid`, `Env::send`, `Env::make_ref`,
`Env::error_tuple`, portable ETF conversion, Serde conversion, and
`schedule::consume_timeslice`. As on stock BEAM, side effects performed by
callback code outside the registration transaction cannot be rolled back.
Destructor/down execution and independent resource monitors use the
scheduler-owned auxiliary lane described in
[Using Rustler resources](rustler-resources.md). Safe resource-backed
binaries created with `ResourceArc::make_binary` retain the resource allocation
and can later decode back to that exact resource while an owner remains.

Ordinary Rust values keep Rustler's BEAM shapes. `Option<T>` uses `nil`, while
an ordinary `Result<T, E>` uses `{:ok, value}` or `{:error, reason}`. This is
different from `NifResult<T>`, whose error arm controls how the NIF itself
fails:

```rust
use std::collections::HashMap;

#[rustler::nif]
fn find(scores: HashMap<String, i64>, name: String) -> Option<i64> {
    scores.get(&name).copied()
}

#[rustler::nif]
fn validate(score: i64) -> Result<i64, &'static str> {
    (score >= 0).then_some(score).ok_or("negative")
}
```

BEAM callers see the usual values:

```elixir
42 = PortedNif.Native.find(%{"Ada" => 42}, "Ada")
nil = PortedNif.Native.find(%{}, "Ada")
{:ok, 42} = PortedNif.Native.validate(42)
{:error, "negative"} = PortedNif.Native.validate(-1)
```

### Iterate over a map without depending on pair order

Decode `MapIterator<'call>` when a normal NIF needs the original BEAM keys and
values rather than a Rust `HashMap`:

```rust
use rustler::{Decoder, MapIterator};

#[rustler::nif]
fn sum_map_values(iterator: MapIterator<'_>) -> rustler::NifResult<i64> {
    iterator.map(|(_key, value)| value.decode::<i64>()).sum()
}
```

`MapIterator::new(term)` is also available when the function already has a
`Term<'call>`. The iterator implements `DoubleEndedIterator`, so `next()` and
`next_back()` can be mixed; they meet in the middle without returning a pair
twice. The root path above and `rustler::types::map::MapIterator` both match
Rustler 0.37.4.

Neither OTP nor Rustler defines map iteration order. One map instance keeps a
stable order for its call environment, and reverse traversal mirrors that
order, but another runtime can choose a different order. Reduce, search, or
collect into a map when source must behave identically on stock BEAM and DREAM;
do not expose the visited sequence as a portable protocol.

DREAM takes an eager snapshot of the pairs when constructing the iterator, so
construction takes O(map size) time and storage. The iterator and every term it
yields remain tied to that normal or dirty call's arena and cannot cross
threads. Keep large normal-call walks bounded or cooperate with the scheduler
through `consume_timeslice`; schedule genuinely blocking work as dirty.

### Build a binary during one call

Use `NewBinary` when a NIF knows the final byte length and wants a
mutable buffer tied to that call. Fill it, then consume it into `Binary` or
`Term` before returning:

```rust
use rustler::{Binary, Env, NewBinary, Term};

#[rustler::nif]
fn build_new_binaries<'a>(env: Env<'a>) -> (Binary<'a>, Term<'a>, Binary<'a>) {
    let mut binary = NewBinary::new(env, 4);
    binary.copy_from_slice(b"beXm");
    binary[2] = b'a';

    let mut term = rustler::types::binary::NewBinary::new(env, 4);
    term.copy_from_slice(b"term");

    (binary.into(), term.into(), NewBinary::new(env, 0).into())
}
```

The checked example returns two filled binaries and one valid empty binary:

```elixir
{"beam", "term", <<>>} = PortedNif.Native.build_new_binaries()
```

The borrow and builder cannot outlive the NIF call or cross to another thread.
`NewBinary` is not an encoder, decoder, resizable buffer, or replacement for
`OwnedBinary`; consuming conversion is what makes its bytes visible as a BEAM
term. A zero-length builder is valid. The same builder works in a dirty NIF's
worker-local arena; its handle still cannot escape that call.

Initialize every byte before converting it. Rustler leaves new storage
unspecified. DREAM zero-initializes it for safe access, but that is not a
portable value guarantee. DREAM currently copies completed nonempty bytes into
its immutable term backing at freeze time. That storage strategy may change,
so use this API for its ownership shape rather than a cross-runtime zero-copy
promise.

The Elixir wrapper calls the earlier functions in the usual way:

```elixir
1410 = PortedNif.Native.checksum(<<0, 1, 2, 255>>)
{%{1 => [<<1, 2, 3>>]}, :tail} =
  PortedNif.Native.echo_term({%{1 => [<<1, 2, 3>>]}, :tail})
```

### Derive the BEAM shape of application data

Rustler's product derives work unchanged when a Rust type should have a
familiar BEAM-side shape. Start with `NifMap` when a plain atom-keyed map is
enough:

```rust
#[derive(rustler::NifMap)]
struct SearchOptions<'a> {
    query: &'a str,
    limit: i64,
}

#[rustler::nif]
fn normalize(options: SearchOptions<'_>) -> SearchOptions<'_> {
    options
}
```

BEAM passes `%{query: "beam", limit: 10}`. The same derive-generated decoder
and encoder run on stock Rustler and DREAM. Extra map keys are accepted during
decode and are absent after the Rust value is encoded again.

Choose the derive by the value BEAM code already uses:

| Rust derive | BEAM value |
| --- | --- |
| `NifMap` | `%{field: value}` |
| `NifTuple` | `{field1, field2}` |
| `NifRecord` with `#[tag = "name"]` | `{:name, field1, field2}` |
| `NifStruct` with `#[module = "MyApp.Value"]` | `%MyApp.Value{...}` |
| `NifException` with `#[module = "MyApp.Error"]` | `%MyApp.Error{...}` with `__exception__: true` when encoded |
| `NifUnitEnum` | snake-case atoms such as `:http_ready` |
| `NifTaggedEnum` | atoms, tagged tuples, or `{tag, map}` according to the variant |
| `NifUntaggedEnum` | the selected variant's inner value, with no tag |

`NifTuple` and `NifRecord` accept named, tuple, newtype, and unit structs.
`NifMap`, `NifStruct`, and `NifException` accept named or unit structs. The
module attribute omits the `Elixir.` prefix; Rustler adds it. Use
`#[rustler(encode)]` or `#[rustler(decode)]` when the Rust type needs only one
direction. Generic values and term-bounded borrows receive the same generated
bounds as Rustler 0.37.4.

An exception derive describes a value; returning it encodes an exception
struct and does not raise by itself. Its decoder follows Rustler's asymmetric
contract: it checks `__struct__` and the declared fields but does not require
the input map to carry `__exception__: true`. Return `NifResult` or another
Rustler error form when the NIF should raise.

DREAM rejects unknown or malformed `#[rustler(...)]` derive options. Rustler
0.37 can accidentally swallow such parser errors, but silently ignoring an
author's requested behavior is not a safe compatibility contract.

Enums use the same Rust declaration as the shape contract. A unit enum is the
smallest form:

```rust
#[derive(rustler::NifUnitEnum)]
enum ServiceState {
    HttpReady,
    NeedsWork,
}
```

BEAM sees `:http_ready` or `:needs_work`. `NifTaggedEnum` keeps a tag when a
variant carries data: `Pair(i64, String)` becomes `{:pair, number, text}`, and
`Detail { code: i64 }` becomes `{:detail, %{code: number}}`. Extra keys in a
named variant's map are accepted during decode and disappear when the Rust
value is encoded again.

`NifUntaggedEnum` is intentionally different: every variant has exactly one
unnamed field, and the BEAM value carries no variant tag. Its decoder tries
the Rust variants from top to bottom and takes the first successful decoder.
Put the most specific or preferred interpretation first when two field types
can both decode the same term.

The current subset includes:

- `#[rustler::nif]`, `rustler::init!`, name overrides, and `Normal`,
  `DirtyCpu`, and `DirtyIo` scheduling;
- normal- and dirty-call `ResourceArc` construction, cloning, dereferencing,
  stable term encoding, owned and borrowed decoding, checked term borrows,
  automatic and manual registration, resource-only modules, and optional
  `load` callbacks;
- primitive, string, vector/list, tuple, `Option`, tagged `Result`, `HashMap`,
  inclusive range, path, truthiness, Erlang-style option, big-integer, binary,
  atom, local-pid, and reference arguments and returns;
- normal- and dirty-call `NewBinary` builders consumed into `Binary` or `Term`;
- normal- and dirty-call, double-ended `MapIterator` traversal with
  unspecified pair order;
- normal- and dirty-call conversion through Rustler's `Decoder` and `Encoder`,
  including application-defined codecs like `UserId` above, subject to the
  dirty VM-capability boundary below;
- all five product derives and `NifUnitEnum`, `NifTaggedEnum`, and
  `NifUntaggedEnum`, with directional selection and generic/lifetime bounds;
- a copyable, call-scoped `Term<'call>` for normal/dirty NIF arguments and
  semantic returns, including `get_env`, same-call `in_env`, `TermType`
  inspection, and safe list, tuple, map, binary, and iodata helpers;
- `NifResult<T>`, all five `Error` variants, `Return<'call>`, and the
  owned-binary special return in normal calls; dirty calls support `BadArg` and
  atom-independent raised term payloads, while `Error::Term` and other
  atom-admitting paths remain gated;
  decode, body, and encode panics raise `nif_panicked`;
- safe Rustler root and `types` aliases/module paths for the shipped surface,
  including `env::Env`, `error::Error`, `return::Return`, and feature-enabled
  `types::BigInt`; the historical empty `derive` Cargo feature is accepted;
  the 0.37.4 default/NIF-version chain and `serde` spelling resolve exactly as
  compatibility/minimum markers rather than C-ABI selectors; and
- a bounded `Env<'call>` surface for `rustler::schedule::consume_timeslice`,
  caller pid/liveness, Latin-1 atom creation and existing-only lookup, atom
  text conversion, process-name lookup, fresh references, portable external-
  term decoding, and `error_tuple`,
  plus `SchedulerFlags` at the crate root and under `schedule` with values
  `Normal = 0`, `DirtyCpu = 1`, and `DirtyIo = 2`.

Treat this as a bounded compatibility surface, not as all of Rustler. The
ported-NIF example compares the supported callback probes with stock OTP,
including their Erlang external term format (ETF) results. Its
[current workflow](#current-examples-and-evidence) builds the application
before running the comparison.

### Work with ordinary atoms, structs, ETF, and hashes

Rustler's built-in atoms and `atoms!` accessors work without a live `Env`.
Custom atom expressions still use Rustler's Latin-1 and 255-character limits:

```rust
rustler::atoms! {
    ready,
    waiting = "still.waiting",
}

#[rustler::nif]
fn is_ready(term: rustler::Term<'_>) -> bool {
    ready() == term
}
```

The equality direction matters: upstream implements `Atom == Term`, not
`Term == Atom`, and DREAM keeps that compile-time contract. Use
`rustler::types::atom::is_truthy(term)` for Elixir truthiness. Only the atoms
`false` and `nil` are falsey; an empty list is truthy.

An accessor caches canonical identity, not admission into a process-global
table. When the Atom becomes a term, DREAM admits its name through the current
VM's atom table. The same accessor can therefore be used by two in-process VMs
while both enforce their own capacity and make the name visible to
`binary_to_existing_atom` afterward.

The Elixir-struct helpers construct and inspect the conventional
`%{__struct__: Module}` marker:

```rust
#[rustler::nif]
fn empty_user<'a>(env: rustler::Env<'a>) -> rustler::NifResult<rustler::Term<'a>> {
    rustler::types::elixir_struct::make_ex_struct(env, "Elixir.MyApp.User")
}

#[rustler::nif]
fn struct_module(term: rustler::Term<'_>) -> rustler::NifResult<rustler::Atom> {
    rustler::types::elixir_struct::get_ex_struct_name(term)
}
```

`Term::to_binary()` returns a fresh `OwnedBinary` in the ordinary,
version-prefixed external term format. Decoding reconstructs the same value.
Do not treat the bytes as a canonical map serialization across runtimes: ERTS
may emit internal HAMT order, while DREAM deliberately emits BEAM term order.

Use the safe Env decoder for bytes that may come from outside your trust
boundary:

```rust
use rustler::{Binary, Env, Term};

#[rustler::nif]
fn decode_one<'a>(env: Env<'a>, bytes: Binary<'a>) -> Option<(Term<'a>, usize)> {
    env.binary_to_term(bytes.as_slice())
}
```

The returned `usize` is the exact number of bytes used by the first term;
trailing bytes are allowed and ignored. There is no default size or nesting-depth
policy ceiling. ETF wire widths, checked lengths and available storage still
constrain decoding; scanning, construction, validation and cleanup are iterative.
Safe decoding accepts only atoms that already exist in this VM. For external
functions, it consults the VM's active export-entry table. That includes imports and inactive stubs, so successful decoding does
not promise that `function_exported/3` is true. Trusted decoding can stage a
new entry; it becomes safe-visible only after a successful code-index commit.
If a trusted internal protocol
intentionally permits new atoms, Rustler exposes the matching unsafe operation:

```rust
# use rustler::{Binary, Env, Term};
unsafe fn decode_trusted<'a>(
    env: Env<'a>,
    bytes: Binary<'a>,
) -> Option<(Term<'a>, usize)> {
    // Safety: the producer is trusted not to exhaust the VM's permanent atom table.
    unsafe { env.binary_to_term_trusted(bytes.as_slice()) }
}
```

Trusted atom admission is permanent, including when it occurs in a module
load callback that later vetoes or panics. Both methods work in ordinary NIFs,
dirty NIFs, and Rustler's optional load callback. A dirty call borrows the
exact VM decoder and atom admission only inside its worker arena. The NIF API
rejects compressed ETF even when the compressed tag is nested. It also accepts
an uncompressed same-VM `LOCAL_EXT` prefix after validating the VM-seeded hash;
foreign or corrupted local bytes fail. Live resource magic references recover
through both portable and local direct ETF without making the bytes owners.

BEAM code can create the same VM-local format with
`term_to_binary(Term, [local])`, including nested local pids, ports, and
references. The compressed form,
`term_to_binary(Term, [local, {compressed, Level}])`, has the same
same-running-VM round-trip contract. Treat either result as an opaque,
short-lived local token: do not compare its bytes across runtimes, persist it,
or send it to another VM. A changed wrapper hash is rejected with `badarg`,
and OTP does not allow `local` and `deterministic` in the same option list.
Use ordinary portable ETF for storage and cross-node or cross-runtime
boundaries.

Choose the hash by purpose. `term.hash_phash2()` is the portable
`erlang:phash2/1` result for BEAM/Rust partitioning or sharding.
Rustler resources participate through their minted magic-reference identity,
the same term family ERTS hashes; no resource allocation address becomes a
portable value.
Native records decoded from ETF retain repeated field names and every value
occurrence. Their `phash2` value follows OTP's VM atom-index order, so record
hashes can depend on the order in which field atoms entered that VM.
`term.hash_internal(salt)` and Rust's `Hash` implementation are VM-local hash
table inputs; their numeric values may change between DREAM, ERTS, or runtime
versions and must not be persisted. Raw `Term::get_erl_type()` is not part of
the shim because its result is a C `sys` enum. Use the safe
`term.get_type() -> TermType` API instead.

`TermType::Binary` is broader than the typed byte decoder: with Rustler's
default NIF 2.15 classification it includes partial-byte bitstrings.
`term.is_binary()`, `Binary::from_term`, and a `Binary<'_>` NIF argument still
require a whole-byte binary and return or raise `badarg` for a partial value.
The retained stock OTP oracle covers copied 511-bit and retained 513-bit
values. Selected-runtime coverage for this intersection belongs with a future
ported NIF.

### Ask about processes from normal or dirty work

A normal NIF runs as the BEAM process that called it. Its `Env` can report that
process, ask whether a local pid is alive, and create or look up atoms through
the VM's atom table:

```rust
use rustler::{Atom, Env, LocalPid, NifResult, Term};

#[rustler::nif]
fn caller_status<'a>(
    env: Env<'a>,
    caller: LocalPid,
) -> NifResult<(bool, String, Term<'a>)> {
    let alive = caller.is_alive(env);
    let status = Atom::from_bytes(env, b"ready")?;
    let status_text = status.clone().to_term(env).atom_to_string()?;
    Ok((alive, status_text, env.error_tuple("not ready")))
}
```

From Elixir or Erlang, these are ordinary values: pass `self()` for the pid,
receive a string for the atom text, and pattern-match the final value as
`{:error, "not ready"}`. Decoding a pid from another node is `badarg`; a
`LocalPid` is specifically local, not merely any term with pid shape.

`Atom::from_bytes` and `Atom::try_from_bytes` interpret bytes as Latin-1.
`Atom::from_str` accepts only characters representable in Latin-1. All three
enforce BEAM's 255-codepoint atom-name limit; the `try_` form returns `None`
without creating an atom. Prefer `try_from_bytes` when input must name an atom
the VM already knows, because atoms are not garbage-collected.

Upstream Rustler represents `Atom` and `LocalPid` as copyable raw handles.
DREAM's canonical identities own reference-counted names, so these two shim
types are intentionally `Clone`, not `Copy`. Clone an `Atom` before a consuming
helper such as `to_term` when it is needed afterward. `LocalPid::is_alive`
borrows DREAM's domain-bearing value: upstream consumes a `Copy` handle and
real dependencies commonly reuse that pid for `Env::send`, so the borrowed
receiver preserves that unchanged-source pattern. Normal calls such as
`pid.is_alive(env)` remain source-compatible. Direct by-value UFCS such as
`LocalPid::is_alive(pid, env)` and explicitly by-value function pointers do
not; switch the former to method syntax and wrap the latter in a closure.

You may retain a shim `LocalPid` across calls. DREAM carries a lightweight,
opaque originating-VM identity beside the visible pid, without retaining the
VM's process table or registries. A later call in the same VM can encode, test,
or send to it. A call in another in-process DREAM VM treats it as foreign:
liveness is false, send returns `SendError`, and encoding fails loudly instead
of letting colliding `nonode@nohost` pid bits address the wrong process.

Dirty NIFs can use the read-only part of that process view too. `LocalPid`
arguments and returns, `Env::pid`, `LocalPid::is_alive`, and
`Env::whereis_pid` use the calling VM's exact pid domain and scheduler-owned
queries:

```rust
#[rustler::nif(schedule = "DirtyCpu")]
fn inspect_while_dirty(
    env: rustler::Env<'_>,
    target: rustler::LocalPid,
) -> (rustler::LocalPid, bool) {
    (env.pid(), target.is_alive(env))
}
```

This grants observation, not general process authority. A dirty worker never
borrows DREAM's process table or the normal call's mutable environment. The
separate `Env::send` capability submits one typed operation back to the
caller's scheduler; it does not turn the read service into a general effect
handle.

### Use the process environment during module load

Rustler's optional `load` callback is process-bound too. OTP runs it with the
real process that called `load_nif/2`, and DREAM preserves that behavior:

```rust
fn load(env: rustler::Env<'_>, owner: rustler::Term<'_>) -> bool {
    let caller = env.pid();
    let Some(owner) = env.whereis_pid(owner) else {
        return false;
    };

    caller.clone().is_alive(env)
        && env.send(&owner, ("native_loaded", caller)).is_ok()
}

rustler::init!("Elixir.MyApp.Native", load = load);
```

The callback uses a private term arena plus a narrow view of the caller's VM.
It can create and look up atoms, encode/decode local pids, inspect liveness,
resolve a local process name, send to a local pid, create references and error
tuples, and use portable ETF or Serde conversion. It does not receive DREAM's
general process environment, process table, or an ambient "current VM."

This distinction matters for lifecycle code: resource destructors and
resource-`down` callbacks use an OTP-created environment that is not attached
to a real application process. DREAM does not treat support for load callbacks
as support for those callbacks. Also remember that registration is
transactional but BEAM side effects are not. If the example sends its message
and then returns `false` or panics, the candidate native registration rolls
back, but the already-delivered message remains delivered.

### Send a message to a local process

Use `Env::send` when a normal or dirty Rustler NIF—or its module-load
callback—already has a `LocalPid`:

```rust
#[rustler::nif]
fn notify<'a>(
    env: rustler::Env<'a>,
    recipient: rustler::LocalPid,
    message: rustler::Term<'a>,
) -> Result<(), rustler::env::SendError> {
    env.send(&recipient, message)
}
```

For blocking or CPU-heavy work, the same source can select a dirty scheduler:

```rust
#[rustler::nif(schedule = "DirtyIo")]
fn notify_after_io<'a>(
    env: rustler::Env<'a>,
    recipient: rustler::LocalPid,
    message: rustler::Term<'a>,
) -> Result<(), rustler::env::SendError> {
    env.send(&recipient, message)
}
```

The message is encoded in this call's environment. Success means delivery won
the target-exit race; a dead target or an exiting sender returns the opaque
`SendError`. This differs from the BEAM `recipient ! message` operator, which
deliberately reports success for a dead pid. The Rustler method accepts only a
local pid, not a registered name or another send-target shape.

DREAM preserves the less visible ERTS details too: a successful send wakes a
waiting process on the same or another scheduler and remains visible to
ordinary process tracing, with the send trace published before the payload even
when the receiver is itself the tracer. Because Rustler passes a null message
environment, it does not advance or emit sequence tracing and the receiver
preserves its existing sequence token. Dirty sends encode in the worker-local
arena, detach the message, and wait for the caller's scheduler to apply the
same admission, tracing, delivery, and wakeup path as a normal call. The
admitted dirty body still runs to completion after caller death, but a send
attempted after that caller begins exiting returns `SendError`. Initialization
uses the same executor with the real `load_nif/2` caller. A retained pid from
another in-process DREAM VM is rejected before application encoder side
effects in every environment.

### Find a local process by name or pid

Use Rustler's `Env::whereis_pid` when one argument may be either a registered
process name or a local pid:

```rust
#[rustler::nif]
fn find_process<'a>(
    env: rustler::Env<'a>,
    name_or_pid: rustler::Term<'a>,
) -> Option<rustler::LocalPid> {
    env.whereis_pid(name_or_pid)
}
```

An atom returns the live local process registered under that name. An absent
name, a name whose process has exited, a name registered to a port, a port
term, or another term shape returns `nil`. Passing a local pid returns that pid
directly, even if the process has already exited; this direct branch validates
local identity but does not test liveness. Call `LocalPid::is_alive` separately
when liveness matters.

Rustler 0.37.4 has one surprising edge: it recognizes a remote pid as a pid,
then unwraps decoding it as `LocalPid`. That panic reaches callers as
`error:nif_panicked`; DREAM preserves the behavior for source compatibility
rather than turning it into `nil`. Reject remote pids before this helper when
they can come from untrusted input. DREAM supports this lookup from normal,
admitted dirty, and module-load NIF Envs.

### Create a reference for a reply tag

A BEAM reference is a convenient unique tag for matching a later reply. Ask an
ordinary Rustler NIF's call environment to create it:

```rust
#[rustler::nif]
fn fresh_tag<'a>(env: rustler::Env<'a>) -> rustler::Reference<'a> {
    env.make_ref()
}
```

Elixir and Erlang receive an ordinary reference value, so callers can use
`is_reference/1`, compare it for exact equality, place it in a message, or use
it as a map key. DREAM asks the live VM to mint the identity from the calling
VM's canonical local node and the same unique counter space used by monitors and
timers. The shim does not keep a separate counter or guess a node name.

`Reference<'a>` is a small `Copy` wrapper around `Term<'a>`, matching Rustler
0.37.4. It can be decoded from a reference argument, dereferenced to inspect
the underlying term, converted to and from `Term<'a>`, and returned normally.
The lifetime says that the Rust handle belongs to this environment; the BEAM value
returned to the caller remains an ordinary reference after the Rust handle is
gone. Rustler's operation requires an `Env`, not a caller pid. DREAM wires
reference minting for ordinary calls, dirty calls, and module load callbacks.
A dirty call borrows the exact VM's narrow mint only inside its worker arena.
The load callback's narrow capability is bound to its real caller and exact VM;
it does not fabricate a process or use an ambient VM accessor. The reference
and its Rust term handle remain inside either private arena; the lifetime
prevents the handle from escaping.

### Know the current Rustler limits

`Env` must be the first Rust parameter and does not count toward BEAM arity. In
a normal NIF, `rustler::schedule::consume_timeslice(env, percent)` clamps the
percentage as release OTP does, charges the calling process, and reports
whether that process should yield after the charge. In a dirty NIF it is an OTP
compatible no-op returning `false`. Return promptly when it reports `true`;
the call is cooperative and DREAM cannot preempt the Rust body in its middle.
`SchedulerFlags` mirrors those three scheduler classes for code that imports
the enum directly; `#[nif(schedule = "...")]` still uses Rustler's string
attribute spelling.

This is a bounded call-scoped arena, scheduling, atom, ETF, process-query,
process-send, and resource capability, not general `Env` support. `NewBinary`,
`MapIterator`, local-pid codecs/liveness, caller identity, and `whereis_pid`
work through normal, dirty, and initialization call arenas. `Env::send`,
`make_ref`, and portable `binary_to_term` work in all three process-bound
environments. `ResourceArc` construction and codecs work in normal and
admitted dirty calls, but remain vetoed during initialization. Initialization
also supports atom-bearing Serde conversion and may expose bytes from an
already-owned same-VM resource. Resource callbacks, independent monitors, and
safe resource-backed binaries are supported. Ordinary ETF decoding can
recover a still-live resource through the same VM's weak association and
matching registration. Encoded bytes are not owners: they cannot resurrect a
released allocation or import another VM's Rust payload. See
[resource serialization limits](rustler-resources.md#current-limits).
Raw environment constructors, independently owned environments and handleless
worker sends remain outside this profile. Load-callback
resource allocation is different: upstream defines no supported behavior for
it, so DREAM deliberately vetoes its load callback instead of treating
allocation there as a future compatibility feature.
Hand-written `Encoder` and `Decoder` implementations and all eight derives
above are supported in normal NIFs. Dirty calls support the same semantic codec
path, including atom-bearing values and resources through exact VM and loaded
generation handoffs.

`Term<'call>` is a small copyable handle, not an owned Rust value. For a dirty
call DREAM detaches argv on the scheduler, sends only owned storage to the
worker, and rehydrates every argument in one fresh arena there. The selected
result or exception is detached before the worker hands it back. The lifetime
checker prevents the handle, its `Env`, or a borrow from escaping that arena;
source that itself sends a Rustler `Term` through another thread still needs a
DREAM-native owned-value design.

Normal and dirty NIFs each use one live call arena even when the source does
not name an `Env`. Every argument decodes through Rustler's `Decoder`; the
return is then handled by Rustler's semantic return contract. This means a type alias for
`NifResult<Term<'_>>` behaves like its resolved type, `Error::Term(payload)`
returns `{:error, payload}`, `Error::RaiseTerm(payload)` raises that payload,
and `Return::Term` selects an already-rooted term. Invalid Rustler atom names
and panics during decode, the body, or encode all become `error:nif_panicked`
at the same boundary as stock Rustler.

Dirty calls use the same return fold for `BadArg`, atom-naming errors,
`RaiseTerm`, and `Error::Term`. The exact VM is captured before scheduler
handoff and exposed inside the worker only through borrowed, call-bounded
atom/reference/portable-ETF, process-query, and process-send capabilities. This lets
recursive `Atom`/`LocalPid`, all five `Error` variants, atom-bearing serde,
caller/liveness/name queries, `Env::make_ref`, and local-pid `Env::send` match
Rustler without creating an ambient VM accessor. The send effect is a separate
typed capability from those reads. Registered `ResourceArc<T>` values use
another exact-generation capability, so dirty construction, owned or borrowed
decode, and return retain the selected module generation without exposing a
general resource registry.

The lifetime-generic `in_env` methods support checked rebranding within one
callback arena. Copying into an independently owned Rustler environment, raw
C-handle operations, and `Env` constructors remain unavailable. The selected
normal-call boundary keeps callback arguments under the exact process owner;
dirty argv uses detached owned sources. Treat this as value-preserving call
scoping rather than an unconditional zero-copy promise.

Three compatibility details matter when code observes representation rather
than value. Rustler 0.37.4 changed a `Binary` made from iodata so converting or
encoding it produces the flattened binary term, not the original iolist;
DREAM follows that release-specific contract. Map helpers use exact BEAM keys
and reject duplicate keys at construction;
decoding into a custom `HashMap<K, V>` can still collapse distinct BEAM keys
that decode to the same `K`, with a non-portable last-visited winner. Finally,
`Term`'s `Debug` and Rust hash values are diagnostics rather than cross-runtime
formats. DREAM exact-tiebreaks its ordering where ERTS comparison considers,
for example, integer `1` and float `1.0` tied, preserving Rust's `Eq`/`Ord`
contract.

The shim's Cargo package and its standard Erlang/OTP comparison target are
pinned to Rustler 0.37.4.
`big_integer` gates both the optional dependency and `BigInt` exports;
`default` and `nif_version_2_14` through `nif_version_2_17` preserve upstream's
feature chain; and `serde` enables the high-level `rustler::serde` module and
root `SerdeTerm` wrapper described above. These NIF-version names
record source compatibility and a minimum capability level on DREAM; they do
not select a C ABI. Rustler's `allocator` feature is intentionally unavailable
because it installs an ERTS-backed global allocator. Keep Rust's allocator or
use a DREAM-native ownership design instead.

`Binary::make_subbinary` returns a checked view into the source binary. Offset
and length are relative to the current view, so taking a subbinary of a
subbinary works as expected; integer overflow or a range past the end returns
`badarg`. The returned term roots its storage for the call and may be returned
even when the source handle is no longer used.

Backing retention follows OTP. A range of at most 64 bytes is copied into a
small binary, so `binary:referenced_byte_size/1` reports the range length. A
larger range retains the original shared allocation, and the same BIF reports
that allocation's size. This can be useful for cheap parsing, but a long-lived
100-byte view can also keep a multi-megabyte input alive. On the BEAM side,
call `binary:copy/1` when releasing that parent matters more than avoiding one
copy. DREAM and stock Rustler check the `0/1/64/65/128` boundary and nested
views from the same Rust source. The same check includes a whole-byte input at
bit offset one: Rustler still sees a binary, and a large returned view retains
the original root even though its byte slice must be presented in aligned
canonical storage. The unsafe unchecked helper remains unavailable; use the
checked method.

An unchanged Rustler dirty NIF has no cancellation parameter. DREAM's generated
wrapper ignores its synthesized token, so the Rustler body runs to completion
as it does on stock BEAM. A hand-written DREAM dirty BIF may instead accept and
cooperatively check `CancelToken`. Killing the Rustler caller suppresses its
BEAM continuation while the admitted body completes. Its resource owners and
retained module generation remain valid through completion; a resource-backed
binary can keep that allocation alive afterward.

The safe ownership handoff has a setup cost. Immediate values are cheap, but a
large compound argv term must be detached before the scheduler releases it and
then rooted in the worker arena before Rustler decodes it. This is the right
trade for work that genuinely belongs on a dirty scheduler; it does not make a
short codec or small calculation a good dirty NIF. Keep short work normal and
measure large payloads when handoff cost could be material.

DREAM permanently declines these compatibility shapes:

- the general C `erl_nif` ABI and dynamic `.so` loading;
- handleless `OwnedEnv` and arbitrary-thread send patterns; and
- retrofitting DREAM cancellation into an unchanged Rustler dirty body.

Port those designs to DREAM-native functions or processes, or place the native
component behind a separate OS-process boundary.

## Understand what BEAM is calling

A NIF is a native function exposed through the Erlang NIF convention. A BIF is
a function implemented by the runtime. DREAM's `#[bif]` is the common linked
registration surface: DREAM-native authors use it directly, while the Rustler
shim lowers supported `#[rustler::nif]` declarations to it. BEAM callers still
see an ordinary module, function, and arity.

The call belongs to the calling BEAM process. A normal function body runs on
that process's scheduler thread and does not gain a new pid, mailbox, failure
boundary, or supervision policy. That is why a native call fits short work but
is not a substitute for a stateful service.

## Account for reductions and keep normal work bounded

Reductions are the scheduler's cooperative work budget. DREAM charges the
calling process for a BIF so other runnable processes get opportunities to run.
The charge is accounting, not preemption: reaching the budget does not stop a
Rust function in the middle of its body.

Current `#[bif]` cost behavior is deterministic:

- Omitting `cost` charges `1`.
- `cost = 5` or `cost = SOME_U32_CONST` declares a constant cost.
- A string expression such as `cost = "len(arg1) / 16 + 1"` declares a dynamic
  cost. `len(argN)` observes the live term: up to 160,000 list cells, binary
  bytes, tuple arity, or map entries. Other term shapes contribute `1`. The DSL
  supports non-negative integers, `+`, `-`, `*`, `/`, parentheses, and
  `len(argN)`.
- An explicit constant or dynamic expression is authoritative. Base it on the
  operation's source-defined accounting or its algorithmic work rather than a
  guess.

There is no automatic cost-calibration command today. DREAM does have a narrow
construction-time overlay seam for reviewed constants: the executable embeds
the rows, then resolves stateless, process-aware, and environment-aware tables
once while the VM is built. An entry must exactly match its registration pole,
MFA, native package, and Rust declaration origin. Only a normal DREAM `#[bif]`
whose cost was omitted and whose descriptor owns the charge is eligible.
Explicit costs always win. The production overlay is currently empty, so
omitting `cost` still means `1` in every released path.

Measurements can inform a review, but no suggestion silently changes an
explicit cost or a Rustler function's scheduling semantics. Shim-lowered Rustler functions all
retain the stock-compatible one-reduction descriptor baseline and are marked
descriptor-plus-body, even when they do not take `Env`. That forced explicit
metadata is compatibility/report-only provenance, not evidence that the NIF
author measured the cost. An explicit `consume_timeslice` call performs the
additional live body charge and asks whether the NIF should return soon; a
guessed descriptor cost is not a replacement for that cooperative request.

After assembly, `dreamvm inspect native-costs` audits the declarations linked
into that exact executable; add `--json` for the versioned machine-readable
form. The [native cost declaration census reference](../native-cost-census.md)
defines its fields and dispositions. This is read-only declaration evidence,
not measurement, calibration, automatic table generation, or a view of the
resolved runtime tables. Running it changes nothing.

Cost metadata never makes an unbounded normal body safe. Choose the execution
shape from the work:

| Shape | Use it for |
| --- | --- |
| Normal BIF | Short, bounded, non-blocking work that finishes in the current call |
| Dirty CPU or I/O BIF | One bounded call that must leave the scheduler thread; DREAM-native dirty functions use owned inputs and cooperative cancellation |
| Trap | Asynchronous continuation where the caller must park and later resume; dirty scheduling uses this machinery, and lower-level runtime integrations can return traps |
| Native process or typed service | Long-lived work, owned state, a mailbox, backpressure, a separate failure lifecycle, or supervision |

Do not block a scheduler thread while waiting for another process, a condition
variable, or I/O. For a long-lived async operation, a native process is usually
clearer than repeatedly offloading dirty calls. [Performance at the Rust and
BEAM boundary](performance.md) explains the measurement and scheduling
tradeoffs; [Failures and cancellation](lifecycle.md) covers the observable
failure contracts.
