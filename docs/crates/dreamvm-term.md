# `dreamvm-term`

Status: active foundation crate (layer 4).

## Purpose

`dreamvm-term` owns DREAM's in-VM representation of BEAM values. The
interpreter, BIFs, mailboxes, process runtime, and distribution codecs all pass
`Term` values through this layer.

This is a VM-internal foundation crate, not the ordinary Rust application API.
Rust applications should normally use the codecs and owned values re-exported
by `dreamvm-native`; ETF belongs to `dreamvm-etf`, atom-limit policy belongs to
the VM atom table, and process or scheduler ownership belongs to higher layers.

## Public surface

The main public types are:

- `Term`, the tagged BEAM value, with constructors, type predicates,
  projections, comparison, hashing, formatting, and destination-aware copying;
- `ReprView`, `ReprViewMut`, and `ReprOwned`, the supported ways to inspect or
  consume a term without exposing its tagged storage;
- `SortedMap`, `FunClosure`, `FunKind`, and `NativeRecord`, the structured
  payloads used by corresponding term variants;
- `AtomIndex`, `Pid`, `Port`, `Ref`, and `NodeName`, DREAM's VM-facing identity
  wrappers and re-exports;
- `Arena`, `OffHeapScope`, and `OffHeapTerm`, the low-level process-heap and
  detached-storage boundary;
- `BitBinary`, `BinaryBuilder`, `BinaryMatchContext`, and their error and flag
  types, which implement the term-level part of BEAM bit syntax;
- `ResourceRef`, `ErasedResource`, and `MagicPayload`, which carry opaque Rust
  resources and magic-reference payloads through BEAM terms; and
- `BifRef` and `BifResolver`, the compact BIF operand handle used by the IR and
  interpreter.

`Term` represents small and large integers, floats, atoms, references and magic
references, funs, ports, resources, pids, tuples, maps, nil, cons cells,
binaries, bitstrings, binary match contexts, and OTP native records. It also
has an internal non-value sentinel used to return exceptions from generated BIF
wrappers. That sentinel is not a valid mailbox or ETF value.

## Representation

`Term` is `#[repr(transparent)]` over one `u64`. This eight-byte layout is part
of the VM/JIT contract, but the tag layout and heap payload enum remain private.
Callers construct terms with methods such as `Term::int`, `Term::atom`,
`Term::tuple`, and `Term::cons`, then inspect them through `view()` or the
typed accessors.

Small integers in `[-2^60, 2^60 - 1]`, atoms, nil, and the non-value sentinel
are immediate words. Integers outside the immediate range become bignums.
Atoms carry an index into the process-wide immutable atom registry; their
canonical names are recovered when a projection needs an `AtomIndex`.
Cons cells and the remaining values use tagged pointers.

The private tagged kernel is the crate's canonical representation. Its pointer
tagging, provenance recovery, allocation, cloning, and destruction operations
are the narrowly audited `unsafe` boundary approved by ADR 0013. Safe
constructors and projections discharge those contracts for ordinary callers.

## Identity contract

Atoms, pids, ports, references, and node names have one canonical identity in
`erly-symbols` (ADR 0004). `dreamvm-term` may attach an index, generation, or
other compact VM representation, but it does not define a competing identity.
Equality, ordering, hashing, display, and wire conversion ultimately preserve
the canonical value.

`AtomIndex` carries both the canonical atom and a VM table slot. Its packed
fields are an implementation aid, not an equality key. `Pid`, `Port`, and `Ref`
are transparent wrappers over their `erly-symbols` counterparts. `NodeName` is
re-exported directly.

`NodeIndexTable` and `PackedWord` provide dense node and identity packing for
runtime services. They do not describe `Term`'s active pid or port storage;
pids, ports, and references are currently boxed.

## Ownership and copying

The normal arena-enabled runtime has two storage domains:

- process-owned terms may contain cons cells in that process's collectable
  region and process-local boxed payloads; and
- detached terms use heap-independent storage suitable for ETS,
  `persistent_term`, timers, module literals, and cross-thread staging.

`Term::clone()` is an ownership operation within the current domain. It is not
a substitute for copying a term across process heaps. `Term::copy_into()`
performs the destination-aware copy corresponding to OTP's `copy_struct`: it
rebuilds process-owned structure in the destination while retaining immutable
off-heap sharing where that is safe.

Use `OffHeapTerm::detach()` when a value must outlive its source process or be
stored outside a process GC root. Its private field ensures construction goes
through the detach operation. `Arena::off_heap()` and `with_shared_boxes()` are
lower-level runtime tools for the same boundary.

`Arena::for_region(&mut Region)` is an unsafe, lifetime-bound constructor. Its
exclusive borrow prevents the region from moving, being reclaimed, or gaining
a second writer while allocation uses the arena. The borrow does not attach the
region lifetime to copied `Term` values, which may escape it. The caller must
keep every escaped term and copy in the owning process's GC root set until
collection rewrites it, or prove those terms unobservable before reclaiming the
region. A term must never be read after its region is reclaimed. This capability
is for the scheduler and GC, not application code.

The low-level `Term(u64)` type auto-implements `Send + Sync`, so its Rust type
does not encode process-local versus detached ownership. The arena build can
nevertheless use non-atomic `Rc` counts for process-local boxed payloads. A
runtime probe such as `is_atomically_boxed()` can detect the representation but
cannot make an unsafe transfer sound. Runtime code must detach or
destination-copy a value before sharing it across scheduler threads. The
application-facing owned-term API exists to make that boundary easier to use.

## Cargo features

`dreamvm-term` has no default Cargo features, but the base representation still
contains its audited tagged-pointer kernel.

- With neither feature enabled, cons cells use the thread-local slab pool and
  retain per-term RAII ownership. The `safe-cons-box` feature replaces that
  pool with one safe `Box` allocation per cons cell.
- `unsafe-arena` enables process-owned cons regions, destination-aware deep
  copying, and the raw collector primitives in `arena_kernel`. The top-level
  `dreamvm` crate enables this feature by default.
- If feature unification enables both `safe-cons-box` and `unsafe-arena`, the
  safe cons-box ownership path takes precedence. This combination is useful for
  compatibility checking, not as the normal runtime configuration.

The slab pool and arena kernel are separate unsafe mechanisms. The slab pool
amortizes cons allocation while retaining RAII; the arena feature changes cons
ownership to the process GC. ADR 0009 governs their measurement and equivalent
behavior requirements. ADR 0013 governs the always-present tagged-word kernel.

## BEAM semantics

Rust `Eq`, `Hash`, and `Ord` on `Term` use exact BEAM value semantics. The total
term order is:

```text
number < atom < ref < fun < port < pid < tuple < map < nil < list < binary
```

Resources occupy the reference rank as a DREAM extension. Exact equality keeps
integer and float values distinct and compares floats by their exact BEAM term
semantics. `Term::cmp_equiv_eq` implements coercing `==`-family equality, while
`Term::cmp_arith` implements the numeric comparison used by `<`, `=<`, `>=`,
and `>`. These named operations must not be replaced with Rust `==` or `Ord`
when a BIF requires coercing arithmetic semantics.

Maps use a sorted flat representation through 32 entries and a HAMT above that
threshold. Constructors sort and deduplicate keys with later values winning,
matching `maps:from_list/1`. Bitstrings preserve bit offset and length;
whole-byte binaries use shared immutable byte storage.

BEAM-observable behavior is tested against the OTP version pinned in
`mise.toml`. The representation is private so allocator, arena, and packing
changes may not alter equality, ordering, display, hashing, or ETF behavior.

## Dependencies and non-goals

The crate depends only on foundation libraries: `erly-symbols`, `num-bigint`,
`num-traits`, `imbl`, and `smallvec`. It performs no I/O and owns no VM,
scheduler, process table, exception state, atom quota, ETF codec, or BIF
registry.

Do not add scheduler or application policy here. Add a term representation or
projection only when the VM needs it, keep canonical identity in
`erly-symbols`, and put user-facing Rust encoding in `dreamvm-nif` or the SDK
facade.

## Current limitations

- Low-level atom constructors intern into a process-wide registry and do not
  enforce a VM's configured atom limit. Dynamic or untrusted atom names must go
  through the VM atom-table API, which can return `system_limit`.
- `NodeIndexTable`, `PackedWord`, and the generation-bearing packing helpers
  remain public despite having no active pid/port representation consumer.
  Their final visibility should follow the first real runtime use.
- Process-local versus detached ownership is a runtime contract rather than a
  property expressed by `Term`'s Rust type. Cross-thread APIs must continue to
  expose detached owned values rather than raw process terms.

## Verification

Run the crate tests in each ownership configuration:

```bash
cargo test -p dreamvm-term
cargo test -p dreamvm-term --features safe-cons-box
cargo test -p dreamvm-term --features unsafe-arena
cargo test -p dreamvm-term --doc
```

The ordering differential lives in `tests/term_ordering_differential.rs`; the
representation oracle lives in `tests/golden_vectors.rs`; property tests cover
ordering, maps, and bit matching. Criterion benches under `benches/` measure
allocation, copying, maps, bit fields, and closure construction.

Miri checks the unsafe allocation kernels:

```bash
cargo +nightly miri test -p dreamvm-term cons_pool
cargo +nightly miri test -p dreamvm-term --features unsafe-arena arena_kernel
```

Before committing, run the workspace gate:

```bash
just gate
```

See also [ADR 0004](../decisions/0004-identity-types-live-once.md),
[ADR 0009](../decisions/0009-feature-gated-unsafe-performance.md), and
[ADR 0013](../decisions/0013-narrow-term-representation.md).
