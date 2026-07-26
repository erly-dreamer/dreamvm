# Keep Rustler resources when moving a NIF to DREAM

DREAM can run the common Rustler resource pattern unchanged: allocate shared
Rust state in a NIF, return an opaque handle to BEAM code, and accept that
handle in later normal or dirty NIF calls. The same Rust source can run with
Rustler 0.37.4 on stock BEAM and with DREAM's Rustler shim.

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

The checked [ported-NIF example](../../examples/ported-nif/) contains this
pattern and compares its normalized behavior on stock Rustler, the DREAM shim,
and a hand-written DREAM implementation.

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
#[rustler::nif]
fn echo(counter: rustler::ResourceArc<Counter>) -> rustler::ResourceArc<Counter> {
    counter
}
```

Use `&T` when the function only needs the value during this call:

```rust
#[rustler::nif]
fn read_borrowed(counter: &Counter) -> i64 {
    counter.value.load(Ordering::SeqCst)
}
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

## Move long work to a dirty scheduler

Resource arguments and returns use the same source shape in normal and dirty
NIFs. Choose the schedule for the work, not for the resource:

```rust
#[rustler::nif(schedule = "DirtyCpu")]
fn calculate(counter: rustler::ResourceArc<Counter>) -> i64 {
    expensive_calculation(counter.value.load(Ordering::SeqCst))
}

#[rustler::nif(schedule = "DirtyIo")]
fn wait_for_device(counter: &Counter) -> i64 {
    blocking_device_read(counter)
}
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
result has been handed back or discarded.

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
before ordinary Rust `Drop`:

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
```

The callback environment has no caller pid or timeslice. `Env::pid()` and
timeslice consumption are therefore invalid there. A callback send has no
sender process or sender trace event; it preserves the receiver's sequence
token, matching OTP's destructor environment, which has no current process.

Process-monitor `down` callbacks remain unsupported. An automatic declaration
requesting `down` aborts the load attempt before its optional callback runs.
Manual `Env::register` returns `ResourceInitError` without staging that type;
the load callback may handle the error, register other types, and choose its
eventual `true`/`false` result. DREAM never registers a `down` callback and then
ignores it. Rustler's generated callback-presence constants are the authority,
so an explicit `IMPLEMENTS_DESTRUCTOR = false` or `IMPLEMENTS_DOWN = false`
overrides a method exactly as it does upstream.

Code replacement gives the new module generation a distinct resource-type
identity. An old allocation may remain alive and may still be encoded inside
the same DREAM VM, but new code cannot decode it as its newly registered type.
Old code or an admitted dirty worker running under its retained generation can
still decode its old value.
This avoids silently treating two generations' callback code and type
contracts as interchangeable.

An old allocation still invokes its retained old-generation destructor after
purge. The callback may allocate another resource only when that exact
generation is still searchable and the VM is still running. Purged,
replaced, or shutting-down generations reject callback-time allocation rather
than silently selecting newer code.

Resources are VM-local handles. They may move between processes in one DREAM
VM, but encoding one into another DREAM VM is rejected. They also do not have a
portable payload representation. Ordinary ETF can carry their reference
identity, but the in-memory Rust value remains local to the VM that owns it.

## Current limits

Normal, dirty CPU, and dirty I/O calls support `ResourceArc<T>` construction,
owned and borrowed arguments, and resource returns. Dirty support does not add
new resource operations: it carries the same allocation and codec contract
onto the selected worker.

One VM admits at most 1,048,576 simultaneously live Rustler allocations that need
ordinary Rust `Drop` or a custom destructor. Admission reserves finalizer
capacity before returning the handle, so the final owner can always transfer
the payload without a fallible allocation inside `Drop`. Reaching the bound
makes `ResourceArc::new` panic with a finalizer-capacity error, as other
Rustler high-level allocation failures do. Callback-free types for which Rust
reports no drop glue do not consume this capacity.

Do not allocate a `ResourceArc` in the module load callback. Rustler's
constructor calls `enif_alloc_resource`; ERTS has an internal checked-build
assertion that this is "not allowed in load/upgrade" and defines no supported
behavior for the call. Rustler 0.37 exposes no upgrade callback. DREAM masks
normal-call allocation authority while its load callback runs; an attempted
constructor panic is contained and marks a sticky violation, vetoing the load
without publishing the candidate resource types even when callback code catches
the panic. Source verification and DREAM's rejection test therefore replace a
stock-runtime oracle here.

The following remain separate work:

- process-monitor `down` callbacks;
- `ResourceArc::monitor`, demonitoring, and operational `Monitor` values;
- resource-backed binaries; and
- recovering a live resource payload after ordinary ETF encoding and decoding.

For the last item, DREAM currently decodes the reference identity but not its
opaque in-memory payload, so a later resource decode returns `badarg`. This is
separate from ETF's `[local]` option and `LOCAL_EXT` tag. Stock BEAM uses the
ordinary `NEWER_REFERENCE_EXT` representation and keeps a weak, VM-local
association from that identity to the magic resource payload.

That weak association creates three useful cases:

- decoding in the same VM while another owner keeps the resource alive
  recovers the original payload;
- decoding after the final owner disappears produces an ordinary reference,
  which is no longer accepted as that resource type; and
- decoding the bytes in another VM never grants access to the originating
  VM's Rust value.

The encoded binary is not an owner and must not keep the resource alive.
Until DREAM implements and differentially checks those semantics, do not use
ETF as a local resource cache. Pass the original term between local processes
instead.

`down` needs VM-owned monitor identity and race handling because target exit
invokes the callback without destroying the resource. It cannot borrow an
ordinary NIF call's `Env`.

During graceful shutdown, the scheduler drains admitted finalizers before it
reports the VM idle. If abnormal teardown leaves no scheduler capable of
running callbacks, DREAM skips the custom callback and performs ordinary Rust
`Drop` under panic containment. A callback panic and an ordinary `Drop` panic
are each contained. As in safe Rust generally, DREAM cannot promise recovery
when a callback panics and the same value's `Drop` also panics during that
unwind.

Raw `erl_nif` resource APIs and dynamically loaded NIF libraries are outside
the shim by design. If a crate needs those APIs or one of the limits above,
use a hand-written DREAM-native port or keep that path on stock BEAM for now.

## Pick the DREAM-native API for new code

`ResourceArc` exists so supported Rustler source can remain unchanged. New
DREAM-native code normally starts with
`dreamvm_native::resources::Resource<T>`, which integrates with DREAM's native
resource registration, explicit close behavior, and owner tracking. The two
APIs intentionally keep their different lifecycle contracts rather than
sharing a misleading facade.

See [Writing native functions](19-native-functions.md) for choosing between
the Rustler and DREAM-native authoring doors, and [Terms and codecs](02-terms-and-codec.md)
for the wider boundary model. Maintainers extending the callback substrate
should also read the
[resource-finalization design](../design/rustler-resource-finalization.md).
