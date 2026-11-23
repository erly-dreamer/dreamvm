# dreamvm-bif-maps

Layer: 6 (see `crates/xtask/src/check_layers.rs`)

## Purpose

`dreamvm-bif-maps` registers native `maps:*` BIF implementations on
`dreamvm-core-bif` via `CoreBifRegistration`. Its `src/core_bifs.rs` module
provides `maps:update/3`, `maps:take/2`, and `maps:from_keys/2`, complementing
the core map BIFs (`get/2`, `find/2`, `is_key/2`, `put/3`, `remove/2`,
`merge/2`, `keys/1`, `values/1`, `from_list/1`, `to_list/1`, and
`erts_internal:map_next/3`) in `dreamvm-core-bif` and `dreamvm-core-exec`.
Higher-order functions (`fold/3`, `map/2`, `filter/2`, `groups_from_list/2,3`,
`intersect/2`, `merge_with/3`, `with/2`, `without/2`) execute from loaded OTP
`maps.beam`.

The crate is sans-I/O and `#![forbid(unsafe_code)]` (workspace lints). VM
composition roots retain its registrations through
`dreamvm_bif_maps::core_bif_link_anchor()`.

## Resident map boundary

All map operations act directly on the calling actor's `RegionOwner` heap
(`FlatMap` with a shared keys tuple up to `MAX_FLATMAP_ARITY = 32` pairs, and
OTP's 16-way `HDR_HAMT_NODE` hash tries above 32 pairs):

- **Non-map rejection**: `update/3` and `take/2` validate `HDR_FLATMAP` or
  `HDR_HAMT_NODE` first and set `env.bad_culprit = map_w` with `BifErr::BadMap`
  so the runtime raises `{badmap, Map}`.
- **`maps:update/3`**: searches exact keys via `term_eq_exact` (`=:=`, where
  `0` and `0.0` are distinct and `+0.0 =/= -0.0` per OTP 27+/29). Missing keys
  set `env.bad_culprit = key_w` with `BifErr::BadKey` (`{badkey, Key}`); present
  keys rebuild the updated `FlatMap` or `HAMT` without mutating the source map.
- **`maps:take/2`**: removes a matching exact key, rebuilds the remaining map in
  canonical `map_key_cmp` order, and returns `{Value, MapWithoutKey}` (or the
  atom `error` when the key is absent).
- **`maps:from_keys/2`**: walks a proper key list (using a zero-`Vec` stack
  buffer for `<= 32` keys), deduplicates exact keys,
  sorts keys with `map_key_cmp` (respecting `AtomTable` lexical ordering for
  flatmap/HAMT keys), and builds a `FlatMap` or `HAMT` associating every key
  with `Value`. Improper key lists raise `badarg`. A list of more than 32
  keys builds in slices across the caller's turns
  (`dreamvm_core_bif::yielding_maps::FromList::start_keys`), as OTP's trapping
  `maps:from_keys/2` does.

For `erts_internal:map_next/3` iterator paths executed by the core runtime,
small-map integer paths follow OTP validation, while large-map paths decode
packed child indices against DREAM's canonical HAMT trie geometry. Public
`maps:iterator/1,2` and `maps:next/1` round-trip their own iterator tokens
transparently; raw numeric HAMT path integers are VM-local and are not promised
to match C BEAM's internal hash bits.

## Dependencies

- `dreamvm-core-word` (layer 4): `RawWord`, header subtags, and immediate tags.
- `dreamvm-core-heap` (layer 5): `FlatMap`, `HAMT`, `HeapMut`, `TurnRead`,
  `collect_map_pairs`, `map_key_cmp`, and `term_eq_exact`.
- `dreamvm-core-bif` (layer 5): `CoreBifEnv`, `BifVal`, `BifRet`, `BifErr`, and
  `CoreBifRegistration`.
- `inventory`: static BIF slice registration.

## Verification

- Crate unit tests verify `CoreBifRegistration` inventory entries and
  `core_bif_link_anchor()`.
- Dual-engine OTP 29 differential tests in `dreamvm-core-jit`
  (`wave4_peripheral_bifs_otp29`) and CLI map differentials verify `FlatMap`,
  `HAMT` promotion/demotion, `{badmap, _}`, `{badkey, _}`, and `maps.beam`
  iterators across interpreter and Cranelift JIT execution against C BEAM.
- `tests/oracles/maps_oracle.toml` preserves pinned OTP reference vectors.

Run focused checks with:

```bash
mise exec -- cargo nextest run -p dreamvm-bif-maps
```
