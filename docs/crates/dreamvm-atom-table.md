# dreamvm-atom-table

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## Purpose

`dreamvm-atom-table` owns the atom set admitted by one DREAM VM. It provides
the name lookups used by the loader and atom BIFs, enforces the VM's atom cap,
and connects VM admission to the process-wide immediate-atom registry in
`dreamvm-term`.

This split is intentional. A VM owns policy: which names it has seen and how
many it will accept. The Rust process owns representation: an atom term carries
a compact index that must mean the same thing in every co-resident VM. The
canonical identity remains `erly_symbols::Atom`; DREAM does not fork it.

## Public contract

`AtomTable` is safe to share between scheduler threads. Its name maps are split
across 16 `RwLock`-protected shards. Existing-name lookups take one shard's read
lock. Creating a name takes that shard's write lock, reserves capacity with an
atomic counter, and briefly appends to one ordered inventory after canonical
identity succeeds. That inventory is diagnostic VM state, not a second atom
identity or index.

The useful entry points are:

- `AtomLimit::new(capacity)` checks the VM-level configuration domain:
  `8_192..=16_777_216`. Its default is OTP's `1_048_576`.
- `AtomTable::with_limit(limit)` constructs a VM table from that checked
  application-facing value.
- `AtomTable::default()` creates a table with OTP's default one-million-atom
  limit.
- `AtomTable::new(capacity)` sets a known-valid per-VM limit and panics when it
  exceeds the 24-bit representation capacity. This low-level constructor keeps
  zero-capacity tables available for boundary tests and runtime internals.
- `AtomTable::try_new(capacity)` reports invalid user-supplied configuration
  above the representation capacity instead of silently changing it. SDK and
  launcher configuration use `AtomLimit`, which also enforces OTP's minimum.
- `intern(name)` returns the existing identity or admits a new UTF-8 name.
- `intern_latin1(bytes)` decodes an ETF Latin-1 atom to the same canonical
  UTF-8 identity used by `intern`.
- `existing` and `existing_latin1` are read-only predicates for
  `list_to_existing_atom/1` and `binary_to_existing_atom/{1,2}`. They never
  create an atom.
- `contains_existing(name)` performs the same read-only VM-local lookup when a
  caller needs only presence and not the owned `AtomIndex`.
- `by_name` and `by_index` convert between an admitted name and its packed
  identity. `by_index` rejects identities that were not admitted by this VM or
  whose packed fields do not match the process registry.
- `by_raw_index` resolves the numeric node slot used by
  `list_to_ref/1` and `list_to_port/1`, but only when that atom belongs to this
  VM.
- `ord0` exposes OTP's first-four-byte collation key for an admitted identity.
- `names` snapshots names in this VM's successful first-admission order. A
  co-resident VM may have assigned a canonical packed identity earlier without
  changing this order.
- `len`, `is_empty`, and `capacity` report admission state. During a concurrent
  insertion, `len` may briefly include a capacity slot that has not been
  published yet.

Atom names are limited to 255 Unicode codepoints, matching
`MAX_ATOM_CHARACTERS`. The table returns typed errors for an overlong name, a
full VM table, or exhaustion of the shared process representation. Runtime
callers translate resource-limit errors into the appropriate BEAM-level
`system_limit` outcome rather than aborting the Rust process.

## Identity and lifetime

Atoms are append-only. OTP does not garbage-collect atoms, so this crate has no
atom sweep, slot recycling, root walker, or tenant-partitioning hook.

When a VM admits a new name, the table first asks
`dreamvm_term::atom_registry` for its process-wide identity. Every VM that
admits the same name therefore receives the same dense 24-bit index. This is
important for immediate terms and for the numeric remote-node slot in the
printed pid, port, and reference forms.

The process-wide index is not a VM-local admission ordinal. `names()` reads a
separate append-only inventory whose cross-shard write lock is the
linearization point for successful first admissions in that table. Existing
lookups remain sharded and never take that inventory lock. Scheduler siblings
share the same `Arc<AtomTable>` and therefore the same order; independent VMs
do not influence one another's snapshots or crashdump atom sections.

The per-VM cap is checked independently, and scheduler siblings in one VM share
the same table. Several VMs can each stay below their own cap while their
combined distinct names exhaust the process registry; that case is reported as
`ProcessCapacityExceeded` without partially publishing the new VM entry. This
process-wide representation is not a hostile-tenant isolation boundary.

## Allocation ownership

Construction charges the table's shard storage to the current VM's Atom
allocation category and retains that original accounting context. First
admission charges the VM-owned name, ordered inventory growth, shard-map
growth, and any newly allocated canonical registry storage to that same
original category, even when a sibling scheduler performs the admission. A
standalone table constructed without a VM context uses the current VM context
for a later admission, if one exists. Read-only lookups and the temporary
Latin-1 decode do not become retained atom-table storage.

The canonical `dreamvm-term` atom registry is process-wide. An entry created
before VM admission retains its Host origin; an entry first created by this VM
retains that VM's Atom origin after other VMs import the same identity and
even after the first VM shuts down. Imports and clones do not recharge it.
OTP's `erlang.erl` adds `atom_table` blocks equally to `atom` and `atom_used`.
In pinned OTP 29, `erts_atom_get_text_space_sizes` also reports the same
`atom_space` amount as reserved and used. DREAM's table and canonical registry
storage consists of ordinary requested allocation blocks without a separate
text arena; spare logical capacity inside a Vec or map does not create an OTP
`atom_space` reserve. This category join does not certify all atom allocation
contexts or enable `erlang:memory/{0,1}`; the complete query still requires
qualified values for every category and used-block owner.

## Crate boundaries

- `erly-symbols` owns canonical atom identity and UTF-8/Latin-1 construction.
- `dreamvm-term` owns `AtomIndex`, the immediate-term layout, and the
  process-wide append-only registry.
- `dreamvm-atom-table` owns per-VM admission, quotas, and membership checks.
- `dreamvm-etf` owns wire encoding and decoding.
- Term comparison and map-key ordering live in `dreamvm-term`.
- BIF exception mapping lives in the relevant BIF crate.

The crate is sans-I/O and has no async runtime dependency.

## Validation

The test suite covers concurrent duplicate and distinct-name admission, stable
VM-local inventory order despite sibling pre-interning, exact caps, invalid
configuration, UTF-8 and Latin-1 canonicalization, overlong names, cross-VM
identity stability, and rejection of identities not admitted by a VM.
`tests/factorial_atoms.rs` exercises the table with atoms extracted from a real
`.beam` fixture. The process registry owns detailed tests for the OTP-defined
`ord0` formula; this crate checks that its admitted lookup delegates to that
result.

Criterion benchmarks in `benches/intern.rs` cover existing-name, new-name, and
read-only lookup paths. The new-name case admits a fixed batch into a fresh
VM table each iteration; process-registry identities are reused after warmup.
Table construction and populated-table destruction are outside timing. On the
reference development host, existing-name operations should remain under
250 ns per name and new-name admission under 2 us per name. Investigate regressions over 10% before changing the lookup or
locking strategy.

## Performance work

A lock-free name lookup would add reclamation complexity to the VM-owned maps.
It belongs here only if profiles show atom lookup contention; the durable
trigger is recorded in `docs/process/backlog.md`. The current sharded locks keep
the implementation small and make writes and capacity accounting easy to
reason about.
