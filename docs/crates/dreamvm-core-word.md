# `dreamvm-core-word`

Layer: 4 (foundation above `erly-symbols`, with no internal DREAM crate dependencies).

## Purpose

`dreamvm-core-word` defines DREAM's canonical 64-bit tagged word (`RawWord`),
2-bit address-space tag (`SpaceId`), boxed header encoding (`HeaderWord` and
`HeaderSubtag`), lifetime-branded turn handle (`BrandWord<'turn>`), append-only
VM atom interner (`AtomTable`), remote node-generation interner
(`NodeIdentityTable`), generation fun identities (`FunIdentityTable`), and
lossless `erly-symbols` identity bridge (`erly_bridge`). It is a pure
data-representation crate: it owns no heap buffers, scheduler, I/O, or bytecode
decoder.

## Scope

- **64-bit tagged words (`RawWord`, `PrimaryTag`, `SpaceId`).** Encodes native
  61-bit signed small integers (`TAG_SMALL = 0b000`, `SMALL_MIN..=SMALL_MAX`,
  `-2^60..2^60`), immediates (`TAG_IMM = 0b001`: `NIL_RAW`, `EMPTY_TUPLE_RAW`,
  `NON_VALUE_RAW`, `CATCH_VAL_RAW`, atoms, local PIDs, and local ports),
  direct pointers carrying a 2-bit `SpaceId` (`Young`, `Old`, `Literal`,
  `Detached`) for `Cons` (`0b010`), `Tuple` (`0b011`), and `Boxed` (`0b100`),
  headers (`TAG_HEADER = 0b101`), 1-word GC forwarding pointers
  (`TAG_FORWARD = 0b110`), and mid-turn overflow references
  (`TAG_OVERFLOW = 0b111`).
- **Boxed headers (`HeaderWord`, `HeaderSubtag`).** Encodes canonical 7-bit
  subtags (`HDR_TUPLE`, `HDR_FLATMAP`, `HDR_HAMT_NODE`, `HDR_BIG_INT`,
  `HDR_FLOAT`, `HDR_HEAP_BIN`, `HDR_SUB_BIN`, `HDR_REFC_BIN`, `HDR_MATCH_CTX`,
  `HDR_CLOSURE`, `HDR_COLD_HANDLE`, `HDR_NATIVE_REC`, `HDR_LOCAL_REF`,
  `HDR_EXTERNAL_ID`), 8-bit subtag flags (such as `FLATMAP_FLAG_ALL_ATOMS`,
  `FLATMAP_FLAG_SORTED_CANON`, and `BIG_INT_FLAG_NEGATIVE`), 49-bit payload
  lengths (or full 32-bit `u32` branching bitmaps in bits `32..64` for 32-way
  `HDR_HAMT_NODE` head and inner nodes), and the register-only
  `ERR_SENTINEL_TAG` (`0x7D`).
- **Branded turn words and infallible adapters.** `BrandWord<'turn>` carries an
  invariant `'turn` brand so borrowed heap words cannot escape an active read
  scope. `unwrap_infallible` consumes `Result<T, !>` using Rust's never type.
- **VM-global identity tables and pre-indexed frozen atom base (`AtomTable`, `FrozenAtomBase`).**
  `AtomTable::with_bootstrap()` seeds a compact 48-entry `BOOTSTRAP_ATOMS` table
  (`1..=48`) containing the VM's internal static atoms (`ATOM_OK`, `ATOM_ERROR`,
  exception reasons, port and trace atoms) with O(1) slice and hash lookup.
  `FrozenAtomBase` (`frozen_atoms`) provides a deterministic, zero-copy-friendly
  binary format (`DRMFAT01`) and open-addressed `(hash32, id)` O(1) static index
  keeping `1..=48` identical to `BOOTSTRAP_ATOMS` followed by deduplicated UTF-8
  atom names in strict lexical order (`49..=N_frozen`), plus `scan_beam_iff_atoms`
  for extracting `.beam` `AtU8`/`Atom` chunks offline. `AtomTable::with_frozen_base`
  and `AtomTable::with_frozen_base_and_limit` share an `Arc<FrozenAtomBase>` in O(1)
  with zero startup `HashMap` insertions and intern dynamic runtime atoms strictly
  above `N_frozen` in admission order. `AtomTable::seal_to_frozen_base` exports
  an existing table's ordered atoms into an `Arc<FrozenAtomBase>` for snapshot
  sealing, and `AtomTable::with_split_isolate` pairs a shared `FrozenAtomBase`
  with a bounded per-isolate mutable delta governed by `IsolateAtomDeltaPolicy`
  (`RaiseSystemLimit` or `TerminateIsolate`, plus optional per-isolate dynamic
  interning byte accounting). `AtomLimit` enforces the configured `+t`
  atom limit with exact capacity (`AtomLimit::capacity() == requested`).
  `try_intern` interns atoms named by BEAM code or external input and fails with
  `AtomTableFull` at capacity; `intern` creates VM-defined names without the
  check. Looking up an existing atom costs the same on both paths.
- **Local reference ids (`local_ref`).** `alloc_ref_id` is the only source of
  local reference ids: `make_ref/0`, monitors, timers, aliases, call tags, and
  host and NIF references all draw from it, so ids are unique within the OS
  process. Each thread takes 4096-id blocks from one process-wide counter so
  schedulers mint without contention. Ids stay below `2^54`; alias and
  ETS-table flag bits sit above that range. `current_ref_id_watermark` records
  the process-wide monotonic counter at snapshot capture and
  `advance_ref_id_past` advances it on snapshot restore so freshly minted
  references never collide with restored `HDR_LOCAL_REF` terms. `local_ref_numbers` and
  `local_ref_from_numbers` map between a local reference's header payload and
  body word and the three wire reference numbers used by ETF, `ref_to_list/1`,
  term order, and the erly bridge. The first number stays below `2^18`
  (`MAX_REFERENCE`). Work that snapshots, restores, or isolates a VM must not
  assume reference ids restart or stay dense per VM.
- **Remote nodes and fun identities.** `NodeIdentityTable` maps remote
  `(node_name, creation)` pairs to compact `NodeSlot(u32)` handles and holds
  each peer's `DistEntry` connection state. `FunIdentityTable` maps a module
  generation's `mod_id` to its module atom and each lambda's `(index,
  old_uniq)` with lock-free append-only reads so purged generations keep stable
  local-fun ordering.
- **Canonical `erly-symbols` bridge (`erly_bridge`, [ADR 0004](../decisions/0004-identity-types-live-once.md)).**
  Bidirectional conversions between `RawWord` / `AtomTable` /
  `NodeIdentityTable` and `erly_symbols::{Atom, Pid, Port, Ref, NodeName, Mfa}`:
  - Enforces BEAM's `MAX_ATOM_CHARACTERS = 255` Unicode scalar-value cap via
    `intern_atom_checked`, `intern_erly_atom`, and `resolve_erly_atom`.
  - A local pid's `(Number, Serial)` (`local_pid_numbers`,
    `local_pid_from_numbers`) encodes its slot, scheduler home, and generation
    for `NEW_PID_EXT`, `pid_to_list/1`, and `list_to_pid/1`.
  - Provides zero-allocation register-passed local immediate helpers
    (`LocalPidParts`, `LocalPortParts`, `atom_index_to_raw_word`,
    `local_pid_to_raw_word`, `local_port_to_raw_word`,
    `erly_pid_to_local_raw_word`, `erly_port_to_local_raw_word`) plus 2-word
    boxed `HDR_LOCAL_REF` and `HDR_EXTERNAL_ID` encoding via `EncodedIdentity`,
    preserving full 96-bit `[id0, id1, id2]` and up to 5-word `REF_MAX_IDS`
    `DFLAG_V4_NC` references, `creation: u32`, and `NodeName` losslessly.
- **Exact float formatting (`float_fmt`).** `format_float` and
  `format_float_scientific` render `f64` values identically to Erlang's
  `float_to_list(F, [short])` and scientific format, including exact rational
  round-half-to-even midpoint tie breaking without heap-allocated `BigInt`
  intermediates.

## Out of scope

### Out of domain

- **Heap allocation, Cheney collection, and term deep comparison.** Owned by
  `dreamvm-core-heap` (Layer 5), because word encoding must stay independent of
  process memory management.
- **BIF dispatch, scheduling, bytecode loading, and I/O.** Owned by higher
  layers (`dreamvm-core-bif` through `dreamvm-core-exec`).
- **Forking BEAM identity types.** Canonical `Atom`, `Pid`, `Port`, `Ref`,
  `NodeName`, and `Mfa` definitions stay in `erly-symbols` under ADR 0004.

### Deferred (with engineering reason)

- **Atom garbage collection.** `AtomTable` is append-only; a sweep policy would
  depend on the multi-module code purge registry across `dreamvm-core-code` and
  has no consumer.

## Runtime stance

`#![forbid(unsafe_code)]`. Pure synchronous, sans-I/O computation.

## Verification

- Unit tests in `src/lib.rs` cover `RawWord` tagging (`i61` small boundaries),
  `SpaceId` extraction, `HeaderWord` and 32-way HAMT bitmap bitfields,
  `unwrap_infallible`, `AtomTable`, and `NodeIdentityTable`.
- `tests/atom_table_limit.rs` verifies exact `AtomLimit` capacity and
  `AtomTableFull` enforcement at capacity.
- `tests/frozen_atom_base.rs` verifies `FrozenAtomBase` bootstrap-ID invariance,
  deterministic lexical ordering, `DRMFAT01` zero-copy binary round-trips,
  `.beam` `AtU8`/`Atom` scanning, and `AtomTable::with_frozen_base` dynamic
  interning above `N_frozen`.
- Integration tests in `tests/erly_symbols_bridge_otp29.rs` verify lossless
  round-trips for bootstrap and 255-codepoint Unicode atoms, `NodeName` +
  `creation`, local and remote `Pid` and `Port`, 96-bit and 5-word `Ref`, and
  `Mfa`.
- Release `--emit=asm` inspection of `asm_probe_*` functions in `erly_bridge`
  verifies zero `panic_bounds_check` calls and zero `sret` spills on immediate
  local `Atom`, `Pid`, and `Port` conversions.
