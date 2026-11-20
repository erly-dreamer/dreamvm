# `dreamvm-core-word`

Layer: 4 (foundation above `erly-symbols`, with no internal DREAM crate dependencies).

## Purpose

`dreamvm-core-word` defines DREAM's canonical 64-bit tagged word (`RawWord`),
2-bit address-space tag (`SpaceId`), boxed header encoding (`HeaderWord` and
`HeaderSubtag`), lifetime-branded turn handle (`BrandWord<'turn>`), append-only
VM atom interner (`AtomTable`), remote node-generation interner
(`NodeIdentityTable`), and lossless `erly-symbols` identity bridge
(`erly_bridge`). It is a pure data-representation crate: it owns no heap
buffers, scheduler, I/O, or bytecode decoder.

## Scope

- **64-bit tagged words (`RawWord`, `PrimaryTag`, `SpaceId`).** Encodes signed
  61-bit small integers (`TAG_SMALL = 0b000`, `SMALL_MIN..=SMALL_MAX`),
  immediates (`TAG_IMM = 0b001`: `NIL_RAW`, `EMPTY_TUPLE_RAW`,
  `NON_VALUE_RAW`, `CATCH_VAL_RAW`, atoms, local PIDs, and local ports),
  direct pointers carrying a 2-bit `SpaceId` (`Young`, `Old`, `Literal`,
  `Detached`) for `Cons` (`0b010`), `Tuple` (`0b011`), and `Boxed` (`0b100`),
  headers (`TAG_HEADER = 0b101`), 1-word GC forwarding pointers
  (`TAG_FORWARD = 0b110`), and mid-turn overflow references
  (`TAG_OVERFLOW = 0b111`).
- **Boxed headers (`HeaderWord`, `HeaderSubtag`).** Encodes canonical 7-bit
  subtags (`HDR_TUPLE`, `HDR_KEY_TUPLE`, `HDR_FLATMAP`, `HDR_HAMT_NODE`,
  `HDR_BIG_INT`, `HDR_FLOAT`, `HDR_HEAP_BIN`, `HDR_SUB_BIN`, `HDR_REFC_BIN`,
  `HDR_MATCH_CTX`, `HDR_CLOSURE`, `HDR_COLD_HANDLE`, `HDR_NATIVE_REC`,
  `HDR_LOCAL_REF`, `HDR_EXTERNAL_ID`), 8-bit subtag flags (such as
  `KEY_TUPLE_FLAG_ALL_ATOMS`, `KEY_TUPLE_FLAG_SORTED_CANON`, and
  `BIG_INT_FLAG_NEGATIVE`), 49-bit payload lengths or bitmaps, and the
  register-only `ERR_SENTINEL_TAG` (`0x7D`).
- **Branded turn words and infallible adapters.** `BrandWord<'turn>` carries an
  invariant `'turn` brand so borrowed heap words cannot escape an active read
  scope. `unwrap_infallible` consumes `Result<T, !>` using Rust's never type.
- **VM-global identity tables.** `AtomTable` pre-populates bootstrap atoms
  `1..=27` (`ATOM_OK` through `ATOM_UNDEFINED`) with O(1) slice and hash lookup.
  `AtomLimit` carries the `+t` limit with OTP's validation and page-rounded
  capacity. `try_intern` creates atoms named by BEAM code or external input and
  fails with `AtomTableFull` at capacity; `intern` creates VM-defined names
  without the check. Looking up an existing atom costs the same on both paths.
- **Local reference ids (`local_ref`).** `alloc_ref_id` is the only source of
  local reference ids: `make_ref/0`, monitors, timers, aliases, call tags, and
  host and NIF references all draw from it, so ids are unique within the OS
  process. Each thread takes 4096-id blocks from one process-wide counter, so
  schedulers mint without a shared atomic, the property OTP gets from its
  per-scheduler counters. Ids stay below `2^54`; alias and ETS-table flag bits
  sit above that range. The counter is process-global by design: OTP only
  promises uniqueness per node, and a shared space keeps references unique
  across co-resident VMs without threading a VM handle into every producer.
  Work that snapshots, restores, or isolates a VM must not assume reference
  ids restart or stay dense per VM.
  `NodeIdentityTable` maps remote `(node_name, creation)` pairs to compact
  `NodeSlot(u32)` handles without allocating cold slots.
- **Canonical `erly-symbols` bridge (`erly_bridge`, [ADR 0004](../decisions/0004-identity-types-live-once.md)).**
  Bidirectional conversions between `RawWord` / `AtomTable` /
  `NodeIdentityTable` and `erly_symbols::{Atom, Pid, Port, Ref, NodeName, Mfa}`:
  - Enforces OTP's `MAX_ATOM_CHARACTERS = 255` Unicode scalar-value cap via
    `intern_atom_checked`, `intern_erly_atom`, and `resolve_erly_atom`.
  - Provides zero-allocation register-passed local immediate helpers
    (`LocalPidParts`, `LocalPortParts`, `atom_index_to_raw_word`,
    `local_pid_to_raw_word`, `local_port_to_raw_word`,
    `erly_pid_to_local_raw_word`, `erly_port_to_local_raw_word`) plus 2-word
    boxed `HDR_LOCAL_REF` and `HDR_EXTERNAL_ID` encoding via `EncodedIdentity`
    (`id2` packed in `HeaderWord::payload` and `(id1 << 32) | id0` in `word1`,
    matching `RegionOwner` Cheney GC and `etf_wire`), preserving full 96-bit
    `[id0, id1, id2]` and up to 5-word `REF_MAX_IDS` `DFLAG_V4_NC` references,
    `creation: u32`, and `NodeName` losslessly.
- **OTP-exact float formatting (`float_fmt`).** `format_float` and
  `format_float_scientific` render `f64` values byte-for-byte identically to
  OTP's `io_lib:format("~w", [F])` (`float_to_list(F, [short])`) and
  `sys_double_to_chars_ext`, including exact rational round-half-to-even
  midpoint tie breaking without heap-allocated `BigInt` intermediates.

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

- **Atom garbage collection.** `AtomTable` is append-only, as OTP's is; a
  sweep policy would depend on the multi-module code purge registry across
  `dreamvm-core-code` and has no consumer.

## Runtime stance

`#![forbid(unsafe_code)]`. Pure synchronous, sans-I/O computation.

## Verification

- Unit tests in `src/lib.rs` cover `RawWord` tagging, `SpaceId` extraction,
  `HeaderWord` bitfields, `unwrap_infallible`, and `NodeIdentityTable`.
- Integration tests in `tests/erly_symbols_bridge_otp29.rs` verify lossless
  round-trips for bootstrap and 255-codepoint Unicode atoms, `NodeName` +
  `creation`, local and remote `Pid` and `Port`, 96-bit and 5-word `Ref`
  (including legacy 2-word `HDR_LOCAL_REF` decoding), and `Mfa`.
- Release `--emit=asm` inspection of `asm_probe_*` functions in `erly_bridge`
  verifies zero `panic_bounds_check` calls and zero `sret` spills on immediate
  local `Atom`, `Pid`, and `Port` conversions.
