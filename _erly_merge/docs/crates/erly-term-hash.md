# erly-term-hash

Status: ready
Release: v0.1
Layer: 1 (see xtask layer map)

## What this crate is

`erly-term-hash` is the representation-neutral implementation of OTP's two
portable term hash algorithms:

- `make_hash2`, the 32-bit core behind `erlang:phash2/1,2`; and
- `make_hash`, the frozen legacy core behind `erlang:phash/2`.

The crate owns the mixing constants, traversal schedules, range helpers, and
typed limits once. A concrete term crate supplies a borrowed structural view
through `TermSource`; the hashing core does not require terms to be copied or
converted into `erly_etf::Term`.

The first adapter lives in `erly-etf`. DREAM's tagged in-VM term uses the same
core through the bounded event stream. This separation is deliberate: placing
the algorithm in `erly-etf` would make an in-memory VM allocate an owned
wire-term graph before hashing and would encourage parallel implementations.

## Start here

Most callers use a concrete term crate's convenience function. For
`erly_etf::Term`:

```rust
use erly_etf::{Term, portable_hash};

let term = Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(2)]);
let full = portable_hash::make_hash2(&term).expect("supported term");
assert_eq!(portable_hash::phash2(&term).unwrap(), full.hash & ((1 << 27) - 1));
```

`HashOutcome::nodes` is the number of term nodes visited by the iterative
walk. VMs can use it to charge reductions without walking the term a second
time.

## Scope

### Public data and adapter contract

- `TermSource<'a>` describes one borrowed term graph. Its `Node` handle is
  `Copy`; the hash stack stores handles, never owned terms.
- `TermView<'a, Node>` describes immediate values and compound shape.
  Tuple, map, fun-environment, and native-record children are fetched through
  indexed adapter methods so the core alone owns traversal order.
- `BigInteger<'a>` carries sign plus canonical little-endian base-256
  magnitude bytes. Adapters may borrow or use `Cow::Owned` for representations
  that need a narrow conversion.
- `BitString<'a>` carries canonical MSB-first bytes plus exact bit length.
- `RecordValueOrder` distinguishes an adapter that can reproduce OTP's
  atom-table-index record storage order from one that cannot.
- `HashOutcome { hash, nodes }` returns the full 32-bit hash and traversal
  work count.
- `PortableHashStream` accepts serialization-complete semantic events and
  retains the distinct `make_hash2` or legacy `make_hash` continuation across
  bounded slices. `try_reserve_events` prepares the exact frame growth before
  a slice; a capacity refusal consumes no event and changes no hash state.
- Native-record streams announce each value's atom-table index. The stream
  rejects a decreasing value schedule instead of silently hashing
  definition-order values. Equal-index occurrences retain definition order
  and multiplicity.
- `HashError` reports an unsupported additive term, missing native-record
  ordering information, or a broken adapter invariant. It never substitutes
  a plausible-looking hash.
- `SelectedBlockHash` and `block_hash` expose OTP's 12-byte lookup2 byte-block
  hash (`erl_term_hashing.c::block_hash` and `erts_iov_block_hash`) directly for
  callers such as `LOCAL_EXT` (`tag 121`) wire codecs, loading full 12-byte
  blocks as three little-endian `u32` words without per-byte staging.

### Algorithms

- `make_hash2` is transcribed from OTP 29
  `erts/emulator/beam/erl_term_hashing.c::make_hash2_helper`.
- `phash2` applies the `erlang:phash2/1` 27-bit mask.
- `phash2_range` implements the `1..=2^32` `phash2/2` range contract.
- `make_hash` is the distinct legacy algorithm in
  `erl_term_hashing.c::make_hash`.
- `phash_range` implements `phash/2`'s one-based result and `2^32` special
  case.
- Every compound walk is iterative. List byte batching, tuple order,
  fun-environment order, map pair XOR folding, and native-record definition
  hashing match OTP's schedules.

### Supported BEAM values

The core covers value-normalized integers, floats, atoms, nil, proper and
improper lists, tuples, maps, binaries and bitstrings, pids, ports,
references, external and local funs, and native records where the adapter can
provide the information OTP uses.

Native records have a real portability boundary in OTP 29. Their definition
hash uses declaration-order field names, while two-or-more instance values are
walked in VM atom-table-index order. `RECORD_EXT` preserves the former but not
the latter. An ETF adapter therefore hashes empty and single-field records and
returns `HashError::NonPortableNativeRecordOrder` for multi-field records.
A VM adapter that retains atom-table indexes can cover that shape exactly.
Repeated field names are accepted by pinned OTP's external decoder. The indexed
walk sorts by atom index and original field ordinal, retaining every value.
This reproduces the observed equal-key order of the pinned OTP build; its C
`qsort` comparator returns equality without specifying a portable tie order.
Streams accept nondecreasing indexes and rely on the adapter to provide equal
occurrences in that original ordinal order. No atom-index registry or field
value copy is introduced.

Legacy `phash` native-record hashing is rejected explicitly until an adapter
can reproduce OTP's internal record-definition term. Native records did not
exist when legacy DETS `phash` files were produced, so callers can use an
exact fallback instead of inventing a value.

## Out of scope

### Out of domain

- A canonical owned term type. `erly-etf` owns wire terms; VMs own their
  runtime terms.
- Rust's `Hash` trait or randomized map hashing. OTP portable hashes are
  protocol values, not a denial-of-service-resistant host hash.
- Hash table, DETS, ETS, or routing policy. This crate calculates the exact
  hash word; consumers decide how to use it.
- Scheduler trapping and reduction policy. The whole-call API returns a node
  count and the event API exposes bounded progress, while the VM owns slice
  size, reduction charging, source rooting, cancellation, and retry policy.
- I/O, async, logging, global atom tables, or runtime state.
- DREAM-only resources and internal sentinels. A concrete adapter reports
  them as unsupported or applies an explicit higher-level additive policy.

### Deferred

- Exact legacy `phash` for OTP 29 native records. The algorithm sees internal
  record-definition layout that portable `RECORD_EXT` does not preserve.
  Implement only when a VM adapter has a source-verified complete model.

## Correctness and verification

The committed oracle corpus records full `make_hash2` and `make_hash` values
from the `mise.toml`-pinned OTP 29 runtime. It covers every supported term
family, integer and binary boundaries, map order independence, improper
lists, funs, identities, and the native-record portability boundary.

The adapter suite also hashes 100,000-level list and tuple shapes. These tests
prove the algorithm and the `erly-etf` adapter do not recurse on the Rust call
stack. The differential authority is OTP source and live OTP output; golden
values are never adjusted to make an implementation pass.

Streaming binary tests compare every final block remainder across byte-chunk
boundaries with the whole-call block core. Pinned OTP vectors also cover empty
binaries and short sendfile payloads. The final block reserves the low byte of
its third accumulator for length; an empty binary keeps its initial constant
without mixing a final block, as `make_hash2_helper` specifies.

## Dependency and feature posture

Zero dependencies, no features, `std` only, and `#![forbid(unsafe_code)]`.
Concrete adapters depend downward on this crate; this crate never depends on
them.

## Definition of done for v0.1

- Both algorithms and range helpers are source-transcribed and oracle-locked.
- The borrowed adapter covers the full `erly_etf::Term` domain, with typed
  native-record boundaries.
- Deep list and tuple tests prove iterative traversal at 100,000 levels.
- `erly-etf` exposes a friendly convenience module without copying algorithm
  constants or traversal logic.

Indexed DETS lookup remains consumer work. DREAM supplies the first live
bounded-stream consumer without moving its scheduler or root policy into this
crate.
