# Keep Rustler resources when moving a NIF to DREAM

DREAM's Rustler shim supports Rustler 0.37.4 `ResourceArc<T>` handles across
normal and dirty NIFs: allocate shared Rust state, return an opaque reference
handle to BEAM code, borrow or clone it in later NIF calls, expose
resource-backed binaries (`make_binary`), and run `destructor` and process
`down` callbacks.

For migration steps and stock-OTP differential verification, see
[Migrating NIFs](../../guides/polyglot/07-migrating-rustler-nifs.md) and the
[Rust BIFs and Rustler NIFs example](../../../examples/07-rust-bifs-and-rustler-nifs/).

## Basic `ResourceArc<T>` declaration and usage

Put interior synchronization inside the resource struct; cloning `ResourceArc`
adds a shared owner to the same allocation:

```rust
use std::sync::atomic::{AtomicI64, Ordering};

struct Counter {
    value: AtomicI64,
}

#[rustler::resource_impl(name = "my-counter")]
impl rustler::Resource for Counter {}

#[rustler::nif]
fn new_counter(initial: i64) -> rustler::ResourceArc<Counter> {
    rustler::ResourceArc::new(Counter {
        value: AtomicI64::new(initial),
    })
}

#[rustler::nif]
fn add(counter: &Counter, amount: i64) -> i64 {
    counter.value.fetch_add(amount, Ordering::SeqCst).wrapping_add(amount)
}

#[rustler::nif]
fn read(counter: rustler::ResourceArc<Counter>) -> i64 {
    counter.value.load(Ordering::SeqCst)
}

rustler::init!("Elixir.MyApp.Native");
# fn main() {}
```

BEAM callers treat the handle as an opaque reference (`is_reference/1`,
`Term::is_ref`, and `TermType::Ref` all recognize it, and repeated encodings of
one `ResourceArc` preserve exact equality, ordering, and map-key identity):

```elixir
counter = MyApp.Native.new_counter(10)
15 = MyApp.Native.add(counter, 5)
15 = MyApp.Native.read(counter)
send(worker, {:counter, counter})
```

## Ownership and owned vs borrowed decoding

| Owner | What cloning/copying does | How Rust accesses `T` |
| --- | --- | --- |
| Rust `ResourceArc<T>` | Increments shared reference count | `Deref<Target = T>` |
| Local BEAM resource term (heap, mailbox, ETS, `persistent_term`, resource binary) | Increments shared reference count when copied | Decoded as `ResourceArc<T>`, `&T`, or `Term::try_get_resource::<T>()` |

- **Owned `ResourceArc<T>` parameter:** retains a Rust owner across calls or
  returns the handle to BEAM.
- **Borrowed `&T` parameter (or `Term::try_get_resource::<T>()`):** borrows
  directly from the call's rooted term without outliving the NIF call.
- **Type and generation check:** decoding requires the exact registered Rust
  type in the exact loaded module generation; mismatched types, DREAM-native
  `Resource<T>` handles, and plain references raise `badarg`.

Rustler resources release automatically when the final Rust and BEAM owner
drops (unlike DREAM-native `dreamvm::resources::Resource<T>`, which also
supports explicit `close()` tombstones). Non-trivial finalization runs as
bounded VM scheduler auxiliary work rather than inline inside GC or arbitrary
host threads.

## Resource-backed binaries (`ResourceArc::make_binary`)

`ResourceArc::make_binary` exposes bytes stored inside a resource as an
ordinary BEAM binary whose lifetime keeps the resource alive:

```rust
struct Packet {
    bytes: Box<[u8]>,
}

#[rustler::resource_impl(name = "packet")]
impl rustler::Resource for Packet {}

#[rustler::nif]
fn packet_bytes<'a>(
    env: rustler::Env<'a>,
    packet: rustler::ResourceArc<Packet>,
) -> rustler::Binary<'a> {
    packet.make_binary(env, |packet| &packet.bytes)
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

- DREAM copies the slice returned by the selector once at construction into
  immutable shared backing and ties its lifetime to the `ResourceArc` owner
  (requiring the selector lifetime to hold for all borrows of `&T`;
  `make_binary_unsafe` is not exposed in DREAM's safe shim).
- Matching NIFs can decode the returned binary (or a sub-binary window larger
  than 64 bytes) back into `ResourceArc<Packet>` or `&Packet`.
- Sub-binaries of `<= 64` bytes (`<= 512` bits) or explicit `binary:copy/1`
  copy independent bytes and release the resource owner; larger sub-binaries
  retain the original resource owner.
- `binary:referenced_byte_size/1` reports `40 + size_of::<T>() + align_of::<T>()`
  (plus monitor trailer when `down` is implemented) and charges virtual binary
  heaps accordingly.

## Dirty NIFs (`DirtyCpu` and `DirtyIo`)

Normal and dirty NIFs accept and return `ResourceArc<T>` and `&T` with identical
signatures:

```rust
# use std::sync::atomic::{AtomicI64, Ordering};
# struct Counter { value: AtomicI64 }
# #[rustler::resource_impl(name = "my-counter")]
# impl rustler::Resource for Counter {}
# fn expensive_calculation(value: i64) -> i64 { value }
# fn blocking_device_read(counter: &Counter) -> i64 { counter.value.load(Ordering::SeqCst) }
#[rustler::nif(schedule = "DirtyCpu")]
fn calculate(counter: rustler::ResourceArc<Counter>) -> i64 {
    expensive_calculation(counter.value.load(Ordering::SeqCst))
}

#[rustler::nif(schedule = "DirtyIo")]
fn wait_for_device(counter: &Counter) -> i64 {
    blocking_device_read(counter)
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

Admitted dirty calls keep their resource owners and module generation alive
until the worker body finishes, even if the calling BEAM process is killed or
`Vm::stop` returns before an external blocking call completes.

## Destructor and process `down` callbacks

### `Resource::destructor`

`IMPLEMENTS_DESTRUCTOR` (inferred automatically by `#[resource_impl]` unless
overridden) runs `destructor` once on a scheduler immediately before `Drop`
after all Rust and BEAM owners release the handle:

```rust
struct Session {
    owner: rustler::LocalPid,
}

#[rustler::resource_impl(name = "my-session")]
impl rustler::Resource for Session {
    fn destructor(self, env: rustler::Env<'_>) {
        let closed = rustler::Atom::from_str(env, "closed").unwrap();
        let _ = env.make_ref();
        let _ = env.send(&self.owner, closed);
    }
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

### `Resource::down` (`env.monitor` / `env.demonitor`)

`IMPLEMENTS_DOWN` enables independent process monitors per resource:

```rust
use std::sync::Mutex;

struct Watcher {
    active: Mutex<Option<rustler::Monitor>>,
}

#[rustler::resource_impl(name = "watcher")]
impl rustler::Resource for Watcher {
    fn down<'a>(
        &'a self,
        _env: rustler::Env<'a>,
        _pid: rustler::LocalPid,
        monitor: rustler::Monitor,
    ) {
        let mut active = self.active.lock().unwrap();
        if active.as_ref() == Some(&monitor) {
            *active = None;
        }
    }
}

#[rustler::nif]
fn watch(
    env: rustler::Env<'_>,
    watcher: rustler::ResourceArc<Watcher>,
    target: rustler::LocalPid,
) -> bool {
    let mut active = watcher.active.lock().unwrap();
    if active.is_some() {
        return false;
    }
    let Some(monitor) = env.monitor(&watcher, &target) else {
        return false;
    };
    *active = Some(monitor);
    true
}

#[rustler::nif]
fn stop_watching(
    env: rustler::Env<'_>,
    watcher: rustler::ResourceArc<Watcher>,
) -> bool {
    let mut active = watcher.active.lock().unwrap();
    let Some(monitor) = active.as_ref().copied() else {
        return false;
    };
    if env.demonitor(&watcher, &monitor) {
        *active = None;
        true
    } else {
        false
    }
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

- Both `destructor` and `down` receive a fresh no-caller `Env` supporting atom,
  reference, ETF, `whereis_pid` / `is_alive`, and no-sender `Env::send`
  operations (`Env::pid()` and `consume_timeslice` are invalid because no
  application process is running).
- Hold the state lock across `env.monitor` / `env.demonitor` updates so an
  immediate target exit cannot race token installation.
- Final resource release cancels remaining monitors without firing `down`; if
  target exit claims `down` first, the resource stays alive until `down`
  returns before `destructor` runs.

## Current limits

- **Per-VM auxiliary reservation ceiling (`1,048,576`):** Each live Rustler
  resource with drop glue or a custom `destructor` and each active resource
  monitor reserves one scheduler-auxiliary slot up front (`ResourceArc::new`
  panics and `env.monitor` returns `None` if exhausted; trivially droppable
  callback-free types consume no slot).
- **No allocation in `load` callbacks:** Calling `ResourceArc::new` during
  `init!(..., load = callback)` is contained and vetoes module load, matching
  ERTS's prohibition on `enif_alloc_resource` during load (`make_binary` on an
  already-held same-VM `ResourceArc` is permitted).
- **Module-generation isolation:** Replacing a module gives the new generation
  a distinct resource-type identity; retained `old` code and in-flight dirty
  workers still decode old allocations, and purged/replaced generations still
  run their original destructor (disallowing new callback-time resource
  allocation once the generation is no longer current).
- **VM-local identity and weak ETF recovery:** Resources cannot be encoded into
  another in-process `Vm`, and distribution carries only their plain
  `NEWER_REFERENCE_EXT` reference identity without recovering the local Rust
  payload on remote round trips. Within the originating `Vm`,
  `term_to_binary` / `binary_to_term`, `LOCAL_EXT`, and `ref_to_list` /
  `list_to_ref` recover the resource handle through a weak association only
  while another live Rust or BEAM owner keeps the allocation alive; serialized
  bytes never keep a resource alive on their own.
- **Shutdown:** Graceful `Vm::stop` cancels unclaimed resource monitors and
  drains queued `down` and `destructor` jobs; abnormal teardown without an
  active scheduler runs ordinary `Drop` under `catch_unwind`.

## Choosing between `ResourceArc<T>` and `dreamvm::resources::Resource<T>`

Keep `ResourceArc<T>` when maintaining shared Rustler 0.37.4 source. For new
DREAM-native code, use `dreamvm::resources::Resource<T>` for explicit `close()`
tombstones, `OnOwnerDown` process tracking, and `#[derive(Inspect)]`
introspection. See [Write Rust functions that BEAM code can call](native-functions.md),
[Terms and the Rust codec](terms-and-codec.md), and
[Failures, exits, and cancellation](lifecycle.md).
