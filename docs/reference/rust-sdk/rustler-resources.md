# Keep Rustler resources when moving a NIF to DREAM

DREAM's Rustler shim models the common resource pattern: allocate shared Rust
state in a NIF, return an opaque handle to BEAM code, and accept that handle
in later calls. Linked normal and dirty Rustler callbacks can allocate, return, and accept
resources after their wrapper commits `load_nif/2`. The external linked consumer
checks exact resource identity through that boundary. The
[Rustler NIF oracle](../../../acceptance/rustler_oracle/) supplies the resource
corpus for the [stock and assembled-DREAM comparison](native-functions.md#current-examples-and-evidence).

## Start with a counter

Put synchronization inside the resource value. Cloning `ResourceArc` shares
the counter; it does not copy it.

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
    counter.value.fetch_add(amount, Ordering::SeqCst) + amount
}

#[rustler::nif]
fn read(counter: rustler::ResourceArc<Counter>) -> i64 {
    counter.value.load(Ordering::SeqCst)
}

rustler::init!("Elixir.MyApp.Native");
# fn main() {}
```

The BEAM side treats the returned value as an opaque reference:

```elixir
counter = MyApp.Native.new_counter(10)
15 = MyApp.Native.add(counter, 5)
15 = MyApp.Native.read(counter)

send(worker, {:counter, counter})
```

Sending the term to another local process shares the same Rust allocation.
The process cannot inspect `Counter`; it can only pass the handle to native
functions that registered the matching resource type.

The retained stock Rustler source contains this pattern. The selected DREAM
resource echo fixture checks that a BEAM round trip preserves one allocation.

## Build the ownership model

There are two kinds of owner, but one allocation:

| Owner | What cloning does | How it reaches `Counter` |
| --- | --- | --- |
| Rust `ResourceArc<Counter>` | Adds a shared owner | `Deref<Target = Counter>` |
| Local BEAM resource term | Adds a shared owner when the term is copied or sent | Decode it in a matching normal or dirty NIF |

The value remains alive while either kind of owner exists. Its ordinary Rust
`Drop` runs once after the final mixed owner disappears. DREAM transfers
non-trivial finalization to a VM scheduler; it does not run application
destruction code inline from process garbage collection, a dirty worker, or an
arbitrary host thread. There is no explicit close operation and no tombstone
state in the Rustler-compatible resource path. That is intentionally different
from DREAM-native `Resource<T>`, whose API supports explicit close and owner
cleanup.

BEAM observes the resource as a reference. Repeated encodings of one
`ResourceArc` retain one stable reference identity, so exact equality, map-key
identity, ordering, and hashing continue to describe the same allocation.
The payload itself stays opaque. `is_reference/1`, Rustler's `Term::is_ref`,
and `Term::get_type() == TermType::Ref` all recognize the handle. The same
classification applies to DREAM-native resource handles even though their
explicit-close lifecycle is different; closing one does not change its BEAM
term type.

## Choose owned or borrowed decoding

Use an owned `ResourceArc<T>` argument when Rust code must keep a handle after
the immediate borrow or return it to BEAM:

```rust
# use std::sync::atomic::{AtomicI64, Ordering};
# struct Counter { value: AtomicI64 }
# #[rustler::resource_impl(name = "my-counter")]
# impl rustler::Resource for Counter {}
#[rustler::nif]
fn echo(counter: rustler::ResourceArc<Counter>) -> rustler::ResourceArc<Counter> {
    counter
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

Use `&T` when the function only needs the value during this call:

```rust
# use std::sync::atomic::{AtomicI64, Ordering};
# struct Counter { value: AtomicI64 }
# #[rustler::resource_impl(name = "my-counter")]
# impl rustler::Resource for Counter {}
#[rustler::nif]
fn read_borrowed(counter: &Counter) -> i64 {
    counter.value.load(Ordering::SeqCst)
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

The borrowed decoder is anchored in the call's rooted term. Rust will reject
code that tries to return that reference as `'static` or move it beyond the
call. `Term::try_get_resource::<T>()` exposes the same checked borrow when a
function starts from a `rustler::Term<'call>`.

Both decoders require the exact registered Rust type in the exact loaded
module generation. A wrong type, an ordinary reference, or an unrelated
opaque reference raises `badarg` through an ordinary NIF argument decoder.
In particular, a DREAM-native resource can be reference-shaped without being
a `ResourceArc<T>` of the requested Rustler type.

## Return resource-owned bytes

Use `ResourceArc::make_binary` when bytes already live inside a resource and
BEAM code should read them as a binary that belongs to that resource:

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

The returned value is an ordinary BEAM binary. Binary equality, hashing,
ordering, pattern matching, sending, and cloning all use its bytes. Behind
that value, the binary keeps the resource alive, so the resource's destructor
runs only after the original `ResourceArc`, the opaque resource term, and every
term referring to the binary are gone. A matching NIF can also decode the
binary, or a larger window onto it, as `ResourceArc<Packet>` or `&Packet`.

DREAM copies the selected bytes once, when `make_binary` builds the binary, and
shares that copy from then on. Stock Rustler points the binary into the
resource's own memory, so DREAM's binary does not see a later change to those
bytes made through interior mutability. Rustler requires them to stay unchanged
anyway.

The selector may return a field, an interior range, an empty range, or static
bytes. DREAM strengthens Rustler 0.37.4's safe selector lifetime so the
compiler accepts only a slice that works for every possible borrow of the
resource. This prevents accidentally capturing unrelated short-lived storage.
The unchecked `make_binary_unsafe` helper is deliberately absent from DREAM's
safe shim.

Derived binary views follow OTP's small-binary rule. Extracting at most 64
bytes, or at most 512 bits, copies the selected value and releases its resource
identity. A larger sub-binary retains the original resource owner, including
through nested large views. `binary:copy/1` always materializes independent
bytes and releases the owner deliberately. Portable ETF encoding,
distribution, and decoding also preserve the byte value but not the local Rust
resource identity.

`binary:referenced_byte_size/1` reports the resource's allocation size for
every retained window, as stock Rustler does: 40 bytes of OTP resource header
plus `size_of::<T>() + align_of::<T>()`, and an aligned monitor trailer for a
type with a `down` callback. Each resource binary and each term reference to a
resource also charges that size to its process's virtual binary heap, so
`max_heap_size` with `include_shared_binaries` counts it. The size depends on
the Rust layout of `T`, so it is not a portable value to compare between
builds. Use it to decide whether to copy a long-lived view.

## Move long work to a dirty scheduler

Resource arguments and returns use the same source shape in normal and dirty
NIFs. Choose the schedule for the work, not for the resource:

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

Use `DirtyCpu` for sustained computation and `DirtyIo` for blocking I/O.
Keep short operations normal: moving them to a worker costs more than running
them directly.

DREAM detaches the resource term before handing it to the worker, preserving
the same opaque allocation and reference identity. Owned `ResourceArc<T>`
values may be returned normally; borrowed `&T` values remain scoped to the
worker call. Once a dirty call is admitted, it runs to completion even if its
calling BEAM process exits and no longer waits for the result. Resource
ownership therefore remains alive until the worker has finished and its
result has been handed back or discarded. Killing the caller prevents its
BEAM continuation from resuming; it does not cancel the admitted Rust body.

`Vm::stop` bounds its application shutdown drain and joins the VM schedulers;
it does not join admitted dirty callbacks. A callback can finish after stop
returns. Its native call capability and resource owners remain alive until
that completion is discarded. Arrange any external device cleanup explicitly
rather than treating VM stop as a worker-join guarantee.

## Understand registration and code versions

`#[resource_impl]` registers automatic resource declarations before the
optional `init!(..., load = callback)` callback. A type declared with
`register = false` must instead be registered through `Env::register::<T>()`
inside that callback. Allocation in an ordinary or dirty NIF succeeds only
when its current module generation registered `T`; an unregistered allocation
panics, matching Rustler's high-level behavior. A destructor may also allocate
while its retained exact generation remains searchable and the VM remains
running.

Rustler's environment-taking `destructor` callback is supported. It runs once
on a scheduler after the final Rust/BEAM owner releases the resource, immediately
before ordinary Rust `Drop`. Every place that holds the resource term is an
owner: a process heap, a message waiting in a mailbox, an ETS row, a
`persistent_term` value, and a Rust `ResourceArc`. When garbage collection or a
process exit drops the last one, the destructor follows, as on OTP:

```rust
struct Session {
    owner: rustler::LocalPid,
}

#[rustler::resource_impl(name = "my-session")]
impl rustler::Resource for Session {
    fn destructor(self, env: rustler::Env<'_>) {
        // This is a fresh no-caller environment. Atom/ref/ETF helpers,
        // local liveness/name lookup, and local Env::send are available.
        let closed = rustler::Atom::from_str(env, "closed").unwrap();
        let _ = env.make_ref();
        let _ = env.send(&self.owner, closed);
    }
}
# rustler::init!("Elixir.DocExample");
# fn main() {}
```

The callback environment has no caller pid or timeslice. `Env::pid()` and
timeslice consumption are therefore invalid there. A callback send has no
sender process or sender trace event; it preserves the receiver's sequence
token, matching OTP's destructor environment, which has no current process.

## React when a process exits

A resource can monitor any live local process and receive `Resource::down`
after that process exits. The resource stays open and usable: a down callback
is a notification, not an ownership transfer or close operation.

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
        return false; // this example permits one active monitor
    }
    let Some(monitor) = env.monitor(&watcher, &target) else {
        return false; // target already exited, belongs to another VM, or VM is stopping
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

A resource that is being destroyed receives no `down` callback: once its last
owner is gone, its destructor removes its monitors instead, as OTP does.

Each successful `monitor` call returns a distinct, copyable token, even for the
same resource and target. Copying or dropping the token does not remove the
monitor. `demonitor` succeeds at most once and only for the resource and DREAM
VM that created that exact token. A resource may keep independent monitors for
multiple processes.

Keep the state lock held while installing or removing a token. A target can
exit immediately after `monitor` succeeds, and a failed `demonitor` can mean
that the callback has already been claimed. The lock lets `down` observe the
installed token and leaves a failed cancellation for that callback to clear.

Target exit queues the callback on DREAM's scheduler-owned resource auxiliary
lane. The callback receives a fresh no-caller `Env`, the exact dead
`LocalPid`, and the exact monitor token. It has the same atom, reference, ETF,
local lookup, and no-sender `Env::send` capabilities as a destructor
environment, but no caller pid or timeslice. Callback panics are contained at
the native boundary.

Resource destruction silently removes monitors that are still active. When
target exit and final resource release race, either destruction removes the
monitor first and no callback runs, or exit first acquires a strong callback
job. In the latter case the resource remains alive until `down` returns, so its
destructor cannot overtake the borrowed callback. This matches OTP's resource
monitor lifecycle and is deliberately separate from DREAM-native
owner-down/explicit-close resources.

Rustler's generated callback-presence constants remain authoritative: an
explicit `IMPLEMENTS_DOWN = false` overrides a method and makes `monitor`
return `None`, exactly as upstream does.

## Put the pieces together

A stateful resource can combine these contracts without adding another
coordination layer. The retained Rustler oracle source includes a watched buffer
that owns:

- an atomic counter updated by ordinary NIF calls;
- immutable bytes exposed through `make_binary`;
- one active process-monitor token behind a mutex;
- a count of delivered `down` notifications; and
- a local receiver for lifecycle messages.

Its end-to-end probe creates the resource at `10`, adds `5`, and keeps only
the retained resource binary. Later NIF calls decode that binary back into the
same resource and read `15`. The probe then observes one target exit through
`down`, cancels a second monitor before its target exits, and finally releases
the retained binary so the destructor reports a final value of `15` and
exactly one down notification.

See
[`WatchedBuffer`](../../../acceptance/rustler_oracle/native/rustler/src/lib.rs) for the
Rust callbacks and NIFs, and
[`rustler_stateful_resource_probe/0`](../../../acceptance/rustler_oracle/lib/ported_nif.ex)
for the BEAM-side ownership barriers. Run the same source on stock OTP and an
assembled DREAM executable using the commands in
[Native functions](native-functions.md#current-examples-and-evidence).

There is deliberately no hand-written DREAM lifecycle twin for this probe.
DREAM-native resources have explicit close and owner-down semantics, while a
Rustler resource is released by the final mixed Rust/BEAM owner. A native port
should express the application's lifecycle with the native resource API
instead of recreating Rustler's last-owner callbacks and binary-backed
resource decoder.

Code replacement gives the new module generation a distinct resource-type
identity. An old allocation may remain alive and may still be encoded inside
the same DREAM VM, but new code cannot decode it as its newly registered type.
Old code or an admitted dirty worker running under its retained generation can
still decode its old value.
This avoids silently treating two generations' callback code and type
contracts as interchangeable.

A resource-backed binary can remain the final owner after its creating process
and dirty caller have exited. It keeps the original allocation and its
registered generation alive. Retained old code can decode that binary as the
old resource type; a replacement wrapper without an activated NIF continues to
raise `nif_not_loaded`. The original destructor runs once after the final
binary or resource owner is released.

An old allocation still invokes its retained old-generation destructor after
purge. The callback may allocate another resource only when that exact
generation is still searchable and the VM is still running. Purged,
replaced, or shutting-down generations reject callback-time allocation rather
than silently selecting newer code.

Resources are VM-local handles. They may move between processes in one DREAM
VM, but encoding one into another DREAM VM is rejected. They also do not have a
portable payload representation. Ordinary ETF can carry their reference
identity, but the in-memory Rust value remains local to the VM that owns it.
DREAM mints that reference from the exact VM identity domain, so matching node
text alone never grants same-VM resource authority. A different VM sees only
the reference value. The originating VM recovers the opaque payload when
the exact reference returns through same-VM `binary_to_term` or textual
`list_to_ref` while another local owner still keeps the allocation alive.

## Current limits

Normal, dirty CPU, and dirty I/O calls support `ResourceArc<T>` construction,
owned and borrowed arguments, and resource returns. Dirty support does not add
new resource operations: it carries the same allocation and codec contract
onto the selected worker.

One VM admits at most 1,048,576 combined scheduler-auxiliary reservations.
Each live Rustler allocation that needs ordinary Rust `Drop` or a custom
destructor holds one, as does each active resource monitor. Admission reserves
queue capacity before returning the allocation or monitor, so process exit and
final release can always transfer work without a fallible queue allocation.
Reaching the bound makes `ResourceArc::new` panic for a finalizable allocation
or makes `monitor` return `None`. Callback-free types for which Rust reports no
drop glue do not consume an allocation reservation.

Do not allocate a `ResourceArc` in the module load callback. Rustler's
constructor calls `enif_alloc_resource`; ERTS has an internal checked-build
assertion that this is "not allowed in load/upgrade" and defines no supported
behavior for the call. Rustler 0.37 exposes no upgrade callback. DREAM masks
normal-call allocation authority while its load callback runs; an attempted
constructor panic is contained and marks a sticky violation, vetoing the load
without publishing the candidate resource types even when callback code catches
the panic. Source verification and DREAM's rejection test therefore replace a
stock-runtime oracle here.

An initialization callback may call `make_binary` on a `ResourceArc` it
already holds from the same DREAM VM. This narrow operation does not grant
allocation or general resource decoding. A resource from another VM is
rejected before the selector runs.

Direct ordinary ETF encoding and VM-bound decoding now preserve a live
resource payload in the same VM. This is separate from ETF's `[local]` option
and `LOCAL_EXT` tag. Like stock BEAM, DREAM writes the ordinary
`NEWER_REFERENCE_EXT` representation and keeps only a weak, VM-local
association from that identity to the magic resource payload.

The weak association creates three useful cases:

- decoding in the same VM while another owner keeps the resource alive
  recovers the original payload;
- decoding after the final owner disappears produces an ordinary reference,
  which is no longer accepted as that resource type; and
- decoding the bytes in another VM never grants access to the originating
  VM's Rust value.

Neither encoded bytes nor a textual reference are owners, so neither keeps the
resource alive. `external_size/1,2` only measures the representation and does
not publish an association. Recovery covers the direct `term_to_binary` /
VM-bound `binary_to_term` path, including Rustler's ordinary environment
codec, both dirty scheduler classes, scheduler-owned destructor and `down`
callback environments, and a same-VM `ref_to_list` / `list_to_ref` round trip.
An expired or foreign textual identity becomes an ordinary reference rather
than resurrecting or importing the Rust value.

The module-load environment uses the same exact-VM ETF decoder, but there is
no valid same-type resource-recovery scenario to expose there: ERTS forbids
allocating that resource during load, and the initial generation cannot
already contain one. DREAM therefore tests initialization ETF decoding and
its VM binding without inventing a provisional resource generation. Resource
recovery is differentially exercised in the normal, dirty, destructor, and
`down` contexts where stock Rustler defines it.

Distribution carries only the resource's ordinary reference identity. A remote
VM cannot access the Rust allocation, and distribution ETF decode does not
currently attach the local resource table: a reference sent to a remote node
and returned over distribution decodes as an ordinary reference rather than
recovering the live resource handle (only same-VM `binary_to_term` and
`ref_to_list` / `list_to_ref` recover a still-live resource today). Expired
allocations and references from a prior node incarnation also remain ordinary
references. Do not use serialized identities as a resource owner.

Run the Rustler oracle resource probes to compare clones, ETF, `LOCAL_EXT`,
textual references, map keys, and normal NIF sends through the same source on
stock OTP and the assembled DREAM application. Focused selected tests separately
cover owner identity and foreign, expired, stale-incarnation, and terminal-VM
fallbacks that a stock Rustler process cannot express across independent VMs.

During graceful shutdown, DREAM cancels active resource monitors that have not
yet been claimed by target exit and drains already-queued callbacks and
finalizers before it reports the VM idle. If abnormal teardown leaves no
scheduler capable of running auxiliary work, DREAM skips custom callbacks and
performs ordinary Rust `Drop` under panic containment. A callback panic and an
ordinary `Drop` panic are each contained. As in safe Rust generally, DREAM
cannot promise recovery when a callback panics and the same value's `Drop` also
panics during that unwind.

Raw `erl_nif` resource APIs and dynamically loaded NIF libraries are outside
the shim by design. If a crate needs those APIs or one of the limits above,
use a hand-written DREAM-native port or keep that path on stock BEAM for now.

## Pick the DREAM-native API for new code

`ResourceArc` exists so supported Rustler source can remain unchanged. New
DREAM-native code normally starts with
`dreamvm::resources::Resource<T>`, which integrates with DREAM's native
resource registration, explicit close behavior, and owner tracking. The two
APIs intentionally keep their different lifecycle contracts rather than
sharing a misleading facade.

See [Writing native functions](native-functions.md) for choosing between
the Rustler and DREAM-native authoring doors, [Terms and codecs](terms-and-codec.md)
for the wider boundary model, and [Failures, exits, and cancellation](lifecycle.md)
for shutdown and destructor timing.
