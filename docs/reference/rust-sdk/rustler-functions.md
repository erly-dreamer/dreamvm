# Keep supported Rustler source

Use this path when an existing Rustler 0.37.4 crate should run on DREAM with
its Rust source and BEAM `@on_load` wrapper unchanged, or when one crate is
shared across standard Erlang/OTP and DREAM. For new DREAM-native functions,
see [Write Rust functions that BEAM code can call](native-functions.md). For
migration steps and OTP differential verification, see
[Migrating NIFs](../../guides/polyglot/07-migrating-rustler-nifs.md) and the
[Rust BIFs and Rustler NIFs example](../../../examples/07-rust-bifs-and-rustler-nifs/).

Point `[rust] manifest` in `dreamvm.toml` at the Cargo crate:

```toml
[project]
name = "ported_nif"
runtime = "elixir"
beam = { kind = "mix" }

[rust]
manifest = "native/ported_nif_rustler/Cargo.toml"
```

When `dreamvm build` sees a `rustler` (`0.37.4`) dependency in the linked
crate, it patches `rustler` to DREAM's source shim automatically and links the
compiled functions into the executable. Rustler's call-scoped `Env` keeps its
0.37.4 API:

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
fn next_user(value: UserId) -> rustler::NifResult<UserId> {
    value.0.checked_add(1).map(UserId).ok_or(rustler::Error::BadArg)
}

rustler::init!("Elixir.PortedNif.Native");
# fn main() {}
```

`Term::in_env` and `Reference::in_env` keep a generic destination lifetime so
helpers with distinct lifetime parameters compile unchanged within one callback
arena (passing an `Env` from a different callback panics; `OwnedEnv` is
unavailable because terms require an explicit VM owner). Linked Rustler crates
run in-process as trusted native code: panics are caught as `nif_panicked`,
while `unsafe` memory errors, FFI faults, or `abort` require a separate OS
process boundary.

## Module-version activation (`erlang:load_nif/2`)

Keep the BEAM wrapper's `@on_load` direct call to `erlang:load_nif/2`
unchanged. On DREAM, `rustler::init!` links the native functions at build time
and `load_nif/2` activates them per VM and module version without loading a
`.so` file:

- the first direct call from a pending or current module version returns `ok`;
- a second call from the same version returns `{error, {reload, Text}}`;
- loading a replacement version of an already-loaded module returns
  `{error, {upgrade, Text}}` in production mode (Rustler 0.37.4 exposes no
  upgrade callback; see [Dev reload](dev-reload.md) for `dreamvm dev` behavior);
- a call from `old` code returns `{error, {old_code, Text}}`; and
- calling via `apply/3` returns `{error, {bad_lib, Text}}`.

Failed `on_load` hooks leave the prior module version active, and code purge or
rollback retires staged registrations with their generation. Intercepted stubs
called before their exact crate, module, and VM generation commits raise
`error:nif_not_loaded`. A crate may register NIFs, resources, or a `load`
callback; an empty `init!` with none of the three is rejected.

## Scheduler-thread query (`is_scheduler_thread`)

```rust
#[rustler::nif]
fn managed_callback() -> bool {
    rustler::thread::is_scheduler_thread()
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

Returns `true` inside normal NIFs, `DirtyCpu` / `DirtyIo` worker bodies,
`init!(..., load = callback)`, and scheduler-owned resource `destructor` and
`down` callbacks; returns `false` on unmanaged Rust threads. Nesting and panic
unwinding restore prior state. `thread::spawn`, `JobSpawner`, and
`ThreadSpawner` are unavailable because they rely on handleless `OwnedEnv`
sends.

## Resource registration during module load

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
# fn main() {}
```

DREAM stages automatic `#[resource_impl]` types first, then runs `load(env, load_info)` outside the code-server
lock. Returning `false`, panicking, or conflicting type names rolls back staged
registrations and fails `load_nif/2` (repeated registration of the same Rust
type and name is idempotent). `load_info` is the term the caller passed to
`load_nif/2`; if DREAM cannot copy it into the load `Env`, for example at a
system limit, `load_nif/2` returns `{error, {load, ...}}` without running
`load`. Do not call `ResourceArc::new` inside `load`:
ERTS forbids `enif_alloc_resource` during load/upgrade, and DREAM contains the
constructor panic as a sticky load veto even if caught. See
[Keep Rustler resources](rustler-resources.md) for ownership, `make_binary`,
`destructor`, and `down` contracts.

Ordinary Rust return types keep Rustler's shapes (`Option<T>` -> `nil` or
value; `Result<T, E>` -> `{:ok, value}` or `{:error, reason}`), distinct from
`NifResult<T>`, which controls NIF-level error returns and raised exceptions:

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
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

## `MapIterator` and `NewBinary`

### `MapIterator<'call>`

```rust
use rustler::{Decoder, MapIterator};

#[rustler::nif]
fn sum_map_values(mut iterator: MapIterator<'_>) -> rustler::NifResult<i64> {
    let total = iterator.try_fold(0_i128, |sum, (_key, value)| {
        Ok::<_, rustler::Error>(sum + i128::from(value.decode::<i64>()?))
    })?;
    i64::try_from(total).map_err(|_| rustler::Error::BadArg)
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

`MapIterator` (`rustler::MapIterator` and `rustler::types::map::MapIterator`)
snapshots map pairs eagerly (`O(size)`) in normal or dirty call arenas and
implements `DoubleEndedIterator`. Because neither OTP nor Rustler specifies map
iteration order, treat the visited order as unspecified across runtimes.

### `NewBinary<'call>`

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
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

Fill every byte of `NewBinary` and convert it into `Binary<'a>` or `Term<'a>`
within the same normal or dirty call; zero-length builders are valid (`<<>>`).

## Product and enum derives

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
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

| Rust derive | BEAM value |
| --- | --- |
| `NifMap` | `%{field: value}` (extra input keys ignored on decode) |
| `NifTuple` | `{field1, field2}` |
| `NifRecord` with `#[tag = "name"]` | `{:name, field1, field2}` |
| `NifStruct` with `#[module = "MyApp.Value"]` | `%MyApp.Value{...}` (Rustler prefixes `Elixir.`) |
| `NifException` with `#[module = "MyApp.Error"]` | `%MyApp.Error{...}` with `__exception__: true` on encode |
| `NifUnitEnum` | snake-case atoms such as `:http_ready` |
| `NifTaggedEnum` | atoms, `{:tag, a, b}`, or `{:tag, %{...}}` |
| `NifUntaggedEnum` | matched variant's inner value without a tag (tried top-to-bottom) |

`#[rustler(encode)]` and `#[rustler(decode)]` select one direction. A
fieldless `NifMap` (a unit or empty-braced struct) encodes `%{}` and decodes
from any term, as in Rustler 0.37.4, so it can serve as a catch-all fallback
variant inside `NifUntaggedEnum`. Unknown or malformed `#[rustler(...)]`
attributes, reserved metadata field names (`__struct__` on
`NifStruct`/`NifException`, and `__exception__` on `NifException`), and
colliding unit-variant or named-field keys in enum derives fail compilation
rather than being ignored. Returning a `NifException` struct encodes a value without raising; use
`NifResult` (`Error::{BadArg, Atom, RaiseAtom, Term, RaiseTerm}`) to fail or
raise.

```rust
#[derive(rustler::NifUnitEnum)]
enum ServiceState {
    HttpReady,
    NeedsWork,
}
# fn main() {}
```

## Atoms, Elixir structs, ETF, hashes, and `Binary::make_subbinary`

### `atoms!` and `elixir_struct`

```rust
rustler::atoms! {
    ready,
    waiting = "still.waiting",
}

#[rustler::nif]
fn is_ready(term: rustler::Term<'_>) -> bool {
    ready() == term
}

#[rustler::nif]
fn empty_user<'a>(env: rustler::Env<'a>) -> rustler::NifResult<rustler::Term<'a>> {
    rustler::types::elixir_struct::make_ex_struct(env, "Elixir.MyApp.User")
}

#[rustler::nif]
fn struct_module(term: rustler::Term<'_>) -> rustler::NifResult<rustler::Atom> {
    rustler::types::elixir_struct::get_ex_struct_name(term)
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

Upstream implements `Atom == Term` (not `Term == Atom`), and
`rustler::types::atom::is_truthy(term)` treats only `false` and `nil` as
falsey. `atoms!` accessors admit their Latin-1 (`<= 255`-codepoint) name into
each calling VM's atom table independently on first term conversion.

### `to_binary`, `binary_to_term`, and `LOCAL_EXT`

```rust
use rustler::{Binary, Env, Term};

#[rustler::nif]
fn decode_one<'a>(env: Env<'a>, bytes: Binary<'a>) -> Option<(Term<'a>, usize)> {
    env.binary_to_term(bytes.as_slice())
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

- `Term::to_binary()` produces version-prefixed ETF `OwnedBinary` (map pair
  order is runtime-specific: DREAM emits BEAM term order).
- `env.binary_to_term(slice)` decodes iteratively, returns `(term, consumed_bytes)`
  ignoring trailing bytes, accepts only existing atoms in the calling VM, and
  rejects compressed ETF tags (matching ERTS `enif_binary_to_term`). Same-VM
  uncompressed `LOCAL_EXT` (`term_to_binary(Term, [local])`) is accepted when
  the VM-seeded hash matches.
- `unsafe { env.binary_to_term_trusted(slice) }` admits new permanent atoms
  from trusted internal payloads across normal, dirty, and `load` callbacks.

```rust
# use rustler::{Binary, Env, Term};
unsafe fn decode_trusted<'a>(
    env: Env<'a>,
    bytes: Binary<'a>,
) -> Option<(Term<'a>, usize)> {
    unsafe { env.binary_to_term_trusted(bytes.as_slice()) }
}
# fn main() {}
```

### Hashing, `TermType`, and `make_subbinary`

- `term.hash_phash2()` computes portable `erlang:phash2/1`;
  `term.hash_internal(salt)` and `Hash` are VM-local table hashes. Use
  `term.get_type() -> TermType` (C-enum `get_erl_type` is omitted).
- Under NIF 2.15 rules, `TermType::Binary` includes bitstrings, whereas
  `term.is_binary()`, `Binary::from_term`, and `Binary<'_>` arguments require
  whole-byte binaries (`badarg` on partial bytes). `Binary` constructed from
  iodata encodes as a flattened binary, matching Rustler 0.37.4.
- `Binary::make_subbinary(offset, len)` returns a checked sub-slice (`badarg`
  on overflow or out-of-bounds). Ranges of `<= 64` bytes copy into a fresh
  binary; larger ranges retain the shared backing allocation.

## Process queries, `Env::send`, `whereis_pid`, and `make_ref`

### `LocalPid`, `Env::pid`, and `Atom` construction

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

#[rustler::nif(schedule = "DirtyCpu")]
fn inspect_while_dirty(
    env: rustler::Env<'_>,
    target: rustler::LocalPid,
) -> (rustler::LocalPid, bool) {
    (env.pid(), target.is_alive(env))
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

- `Atom::from_bytes`, `Atom::try_from_bytes` (`None` without interning when
  absent), and `Atom::from_str` enforce Latin-1 and `<= 255` codepoints.
- Shim `Atom` and `LocalPid` implement `Clone` (not `Copy`), and
  `LocalPid::is_alive` borrows `&self` so `pid.is_alive(env)` followed by
  `env.send(&pid, ...)` works unchanged. Retained `LocalPid` values carry
  originating-VM identity and reject cross-VM sends or encodes.

### `Env::send`, `Env::whereis_pid`, and `Env::make_ref`

Supported across normal NIFs, dirty NIFs (`DirtyCpu` / `DirtyIo`), and module
`load` callbacks:

```rust
#[rustler::nif(schedule = "DirtyIo")]
fn notify_after_io<'a>(
    env: rustler::Env<'a>,
    recipient: rustler::LocalPid,
    message: rustler::Term<'a>,
) -> bool {
    env.send(&recipient, message).is_ok()
}

#[rustler::nif]
fn find_process<'a>(
    env: rustler::Env<'a>,
    name_or_pid: rustler::Term<'a>,
) -> Option<rustler::LocalPid> {
    env.whereis_pid(name_or_pid)
}

#[rustler::nif]
fn fresh_tag<'a>(env: rustler::Env<'a>) -> rustler::Reference<'a> {
    env.make_ref()
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

- `Env::send(&local_pid, msg)` returns `Err(SendError)` when the target process
  is already dead, the calling sender has begun exiting, or `local_pid` belongs
  to another VM (unlike BEAM `!`, which succeeds on dead pids).
- `Env::whereis_pid(term)` resolves a registered local process atom to its live
  `LocalPid`, returns a passed `LocalPid` without checking liveness, returns
  `None` for absent names or ports, and panics (`error:nif_panicked`) on remote
  pids, matching Rustler 0.37.4.
- `Env::make_ref()` mints a `Reference<'a>` (`Copy` wrapper over `Term<'a>`)
  from the calling VM's reference counter space.
- If a `load` callback sends a message and later returns `false` or panics,
  resource/NIF registration rolls back while already-delivered messages remain
  delivered, matching ERTS.

## Scheduling, Cargo features, and permanent declines

- **`consume_timeslice`:** `rustler::schedule::consume_timeslice(env, percent)`
  clamps `percent` as release OTP does, charges the calling process in normal
  NIFs, and returns `true` when the caller should yield (`false` no-op in dirty
  NIFs). `SchedulerFlags` exports `Normal = 0`, `DirtyCpu = 1`, `DirtyIo = 2`.
- **Dirty handoff and caller exit:** Dirty calls detach argv on the scheduler,
  rehydrate arguments in a worker-local arena, and detach the returned value or
  exception on completion. Because unchanged Rustler dirty NIFs take no
  cancellation token, admitted dirty bodies run to completion if their BEAM
  caller is killed while suppressing the dead caller's continuation; see
  [resource serialization and lifetime limits](rustler-resources.md#current-limits).
- **Supported Cargo features on `rustler` (`0.37.4`):** `default`,
  `nif_version_2_14`..`nif_version_2_17`, `derive`, `big_integer` (`BigInt`),
  and `serde` (`SerdeTerm`; see
  [Use Serde values in a Rustler-compatible NIF](rustler-serde.md)). Rustler's
  `allocator` feature is unavailable.

DREAM permanently declines:

- the C `erl_nif` ABI and dynamic `.so` NIF loading in production builds;
- handleless `OwnedEnv` and unmanaged-thread `Env::send` patterns; and
- injecting cancellation parameters into unchanged Rustler dirty NIF
  signatures.

Port workloads that need cancellation, async I/O, or cross-call state ownership
to [DREAM-native functions](native-functions.md) or
[native process homes](process-homes.md).
