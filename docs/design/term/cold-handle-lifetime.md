# Cold handle lifetime

Status: proposed design note, awaiting review before implementation.

## Problem

A cold handle is a NIF resource (Rustler `ResourceArc`, the compat builder's
`b.resource(..)`, `atomics`, `counters`) or a magic reference (for example
`erlang:prepare_loading/2`'s). It lives in the VM's `SharedColdResourceTable`
(`dreamvm-core-heap/src/cold_resources.rs`). A process heap names it with the
two words `[ColdHandle header(kind, generation), slot_idx]`.

Nothing retires a slot when the last term naming it becomes unreachable:

- GC copies the two words and nothing else (the cold-handle layout has no
  traced fields and does not mark).
- Message slabs, ETS rows, and `persistent_term` snapshots copy the words
  without a count.
- Only `prim_file` and `prim_inet` call `retire_handle`, explicitly on close.

So every other resource lives until the VM stops, and Rustler destructors
never run on garbage collection. That is a leak and a BEAM divergence:

- OTP frees a magic binary when its reference count reaches zero.
- OTP runs the resource destructor then.
- Decoding the external form of a released magic reference yields a
  reference that no longer resolves. `dream_atomics_success_diff`'s retired
  case shows this: OTP rejects it, DREAM accepts it.

Main before the runtime cutover had this property, and the current tree
already solves the same problem for off-heap binaries. This note carries
both over.

## What main did, and what carries over

Main's `RegionSetCore` kept a per-process `cold` slot list with young/old
placement:

- Each `ColdSlot` record owned one `Arc` to the resource or magic payload.
- Minor GC dropped unmapped young slots under `catch_unwind`.
- Every copy of a term (relocation, message, detached ETS/persistent_term
  fragment) cloned its own `Arc`.
- The resource dropped on the last `Arc` drop, synchronously on whatever
  thread dropped it.
- A dead magic reference decoded as an ordinary payloadless reference: the
  decoder's lookup of the number failed, as OTP's `erts_magic_ref_lookup_bin`
  does.

Carried over:

- A per-process custody list swept by GC, with young/old placement.
- One strong carrier per copy that outlives its source.
- A dead reference decodes to a plain reference.

Not carried over:

- **Main's heap words named a per-process slot.** This design keeps the
  VM-wide `(slot_idx, generation)` the current heap words, ETF encoding, and
  every BIF lookup already use.
- **Destructors ran synchronously on the dropping thread.** OTP does not do
  that for NIF resources: `nif_resource_dtor_prologue` (`erl_nif.c`)
  schedules the destructor as aux work on the releasing scheduler, or on
  scheduler 1 from a non-scheduler thread. The current
  `PendingFinalizerQueue`, drained by a scheduler under `catch_unwind`, is
  the faithful match and stays.

## Design

### Custody object

Allocating a handle returns `ColdRef = Arc<ColdCustody>`, where `ColdCustody`
holds the handle id and the table:

- **The table slot.** It keeps the value, the existing `keep_count` for Rust
  holders, and a `Weak<ColdCustody>`. The slot never holds a strong custody
  reference.
- **Last drop.** The last `ColdRef` drop calls the table's `retire` for that
  id.
- **Rust holders.** If `keep_count > 0` the existing `deferred_on_keep_drop`
  path parks the entry until the last `KeepGuard` drops.
- **Retirement.** It bumps the slot generation, frees the slot, and queues
  the destructor on the `PendingFinalizerQueue`.

`retire` takes a shard lock, so no custody drop may happen while a
cold-table shard lock is held. Drops happen in GC sweeps, slab and row drops,
and process teardown; none of those holds a table lock today.

### Per-process custody, swept by GC

Each process heap gets a `ColdCustodyTable` beside `OffHeapBinTable`. It
maps `(slot_idx, generation)` to `{ ColdRef, in_old, marked_young }`, and it
reuses the binary table's marking rules:

- **Minor GC.** It clears young marks. Copying a cold-handle box into
  to-space marks its entry, and promotion sets `in_old`. Unmarked young
  entries are then dropped.
- **Full GC.** It also clears `in_old`, so dead old entries drop too.
- **Process exit.** Freeing the heap drops the whole table.

A hash lookup per copied handle box is the marking cost. Handles are rare
next to binaries, so this keeps the heap word format unchanged instead of
adding a per-process index to it.

Every path that puts a handle word into a process heap must register a
carrier in that heap's table:

- **Allocation in a BIF or NIF.** The compat frame's `kept_handles` becomes
  this registration rather than a frame-local keepalive.
- **Message delivery.** The slab's carriers move in.
- **Reading an ETS row or `persistent_term` value.** One clone per handle.
- **`binary_to_term`.** See below.

A heap that already holds an entry for the id keeps one carrier.

### Carriers outside process heaps

- **Message slabs.** `ProcessSlab` gains a `ColdRefVec` beside `ProcBinVec`.
  Freezing a message already walks its nodes for refc binaries; the same walk
  collects a clone for each distinct cold handle. Delivery moves the
  carriers into the receiver's custody table, with no increment. Only
  `ProcessSlab::clone` (multi-delivery) increments.
- **ETS rows.** `DetachedRow` gains a cold carrier list beside `shared_bins`.
  Insert clones from the source heap, and delete or overwrite drops.
- **`persistent_term`.** Snapshots are `DetachedRow`s, so they inherit the
  row carriers. A replaced or erased term drops its carriers when its
  snapshot drops. OTP's delayed literal-area release is an existing
  `persistent_term` concern, not new here.
- **Native and Rust holders.** These keep using `ResourceArc` and
  `keep_count`.

### ETF and the magic-reference marker

Encoding keeps today's form: a local `NEWER_REFERENCE_EXT` with `id0 = slot`,
`id1 = kind`, and `id2 = 0x8000_0000 | generation`. Like OTP's
`term_to_binary` of a magic reference, the encoding holds no carrier.

Decoding (`etf_wire.rs` `local_ref_words`) stops trusting the marker on its
own:

- **Live slot.** The decoder looks the slot up. When the generation matches
  and the `Weak` upgrades, it registers the upgraded `ColdRef` in the
  decoding heap and yields the handle.
- **Dead or reused slot.** It yields a plain local reference built from the
  same three id words. A BIF given that reference raises `badarg` exactly
  where OTP's does (`atomics:get/2` on a released array). The reference
  still prints and compares as a reference.

This keeps runtime-limits2's identity guarantee for live handles: a live
handle round-trips to itself.

### Cost model

- **Messages without handles.** They pay nothing new beyond one header test
  in the existing slab walk.
- **Messages with handles.** One atomic increment per distinct handle at
  freeze. Delivery moves carriers, so there is no second increment.
- **GC.** A hash probe per copied handle, plus a sweep proportional to the
  custody table, which is empty for most processes.
- **What it avoids.** There is no global counter and no cross-VM traffic.
  Copies a process makes within its own heap need nothing, because the
  heap's single entry covers them.

The alternative, a tracing sweep of every heap, mailbox, row, and snapshot
with no counts, avoids the per-handle increment but needs a stop-the-world
or snapshot protocol across schedulers. That costs more and is less
readable than mirroring the binary custody that already exists.

## Validation

- `dream_atomics_success_diff`'s retired case. This adds no new test, only
  the existing assertion.
- A Rustler destructor differential against the stock BEAM NIF oracle. A
  resource dropped by every holder, then a GC, runs its destructor once.
  Messages, ETS rows, and `persistent_term` each keep it alive until
  released.
- A leak bound: the table's `live_count` returns to its start after a loop
  that spawns processes allocating `atomics`, then exits.
- Existing file and inet explicit-close tests: an explicit `retire_handle`
  followed by the last custody drop must retire once, not twice.

## Open questions for review

- Native (host-runtime) process heaps need the same custody table if they
  can hold BEAM terms naming handles.
- Whether `ResourceMonitor` down notifications fire on retirement, as
  `enif_monitor_process` resources expect, or stay owner-exit only.
