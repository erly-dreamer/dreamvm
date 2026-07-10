# ETF map-pair ordering parity (task #33) -- adjudication + byte-match proof

Date: 2026-07-10. Lane E2. Reference: OTP 29.0 source
(`~/github/erlang/otp`), oracle build OTP 29.0.1 (`mise.toml`).

## Summary

The `subsystem-baselines-2026-07-10.md` "Finding #2" flagged `term_to_binary`
map-pair ordering as a MEDIUM parity divergence for atom-keyed flatmaps and
> 32-entry maps. Investigation against OTP source shows this is **not a bug**:
the finding compared DREAM's canonical output against OTP's *plain*
(non-deterministic) output, which is unspecified and, for atom-keyed maps, not
even reproducible across OTP node restarts. DREAM already byte-matches OTP's
`[deterministic]` output -- the only reproducible, contractual map order -- for
every map class. No encoder change was made; the differential coverage was
extended to close the gap the v0.6 480-probe sweep left (it covered neither
atom-keyed nor > 32-entry maps).

## OTP's three map orders (source-verified)

OTP encodes MAP_EXT (tag 116) pairs in one of three orders depending on the map
representation and the `deterministic` flag. All citations are
`erts/emulator/beam/`.

### 1. Plain flatmap (<= 32 entries)

`enc_term` iterates the flatmap's stored key/value arrays directly
(`external.c:3737-3753`, `ENC_MAP_PAIR`). Flatmap keys are stored in
`erts_cmp_flatmap_keys` order (`erl_map.c`, e.g. `:3200`), which for two atom
keys is:

```c
/* erl_utils.h:267 */
ERTS_GLB_INLINE Sint erts_cmp_flatmap_keys(Eterm key_a, Eterm key_b) {
    if (is_atom(key_a) && is_atom(key_b)) {
        return key_a - key_b;          /* raw Eterm = ATOM-TABLE INDEX */
    }
    return erts_cmp(key_a, key_b, 1, 0);
}
```

So **atom** flatmap keys sort by atom-table index (interning order), NOT by
name. Atom indices are assigned in first-seen order and are not stable across
node restarts or differing module-load orders. Non-atom keys (integers, etc.)
sort by `erts_cmp` = full term order.

Observed (OTP 29.0.1, `escript`):

- `term_to_binary(#{a=>1,b=>2,c=>3})` => pairs in order **c, a, b**
  (`[131,116,0,0,0,3, 119,1,99,..3, 119,1,97,..1, 119,1,98,..2]`).
- Building the same map with `maps:from_list([{c,3},{b,2},{a,1}])` gives the
  identical **c, a, b** -- insertion order is irrelevant; it is pure atom index.

### 2. Plain hashmap (> 32 entries)

`enc_term` walks the HAMT tree (`external.c:3762-3806`, `ENC_HASHMAP_NODE` at
`:3388`), emitting leaves in hash-tree traversal order. Reproducible only by
replicating erts's internal map hash and node bitmap layout.

Observed: `bigatom_plain` / `bigint_plain` come out scrambled
(e.g. int keys `39,22,26,27,5,25,...`).

### 3. `[deterministic]` (any map)

Under `DFLAG_DETERMINISTIC`, both the flatmap arm (`external.c:3741-3748`) and
the hashmap arms (`:3767`, `:3788`) copy the pairs into `map_array` and sort
with `map_key_compare`:

```c
/* external.c:3201 */
static int map_key_compare(Eterm *a, Eterm *b) {
    Sint c = CMP_TERM(*a, *b);   /* erts_cmp(a,b,exact=1,0) */
    ...
}
```

`CMP_TERM` orders atoms by `erts_cmp_atoms` (`erl_utils.h:193`): compare the
UTF-8 name bytes lexicographically (`ord0` packs the first 3 bytes + 7 bits of
the 4th, then `memcmp` from index 3), with `len_a - len_b` as the final
tie-break. That is exactly a lexicographic byte comparison with shorter-prefix
first -- byte-for-byte identical to Rust's `str: Ord`.

Observed (`[deterministic]`):

- `#{a,b,c}` => a, b, c.
- `#{ab=>1,a=>2,abc=>3,b=>4}` => **a, ab, abc, b** (the discriminating case:
  prefix-first, then byte order -- `a < ab < abc < b`).
- 40-entry atom map `k1..k40` => string order `k1,k10,k11,..,k19,k2,..,k9`.
- 40-entry int map => `1,2,..,40`.

## DREAM's behaviour

`dreamvm-term::SortedMap` (`Repr::Map`, the <= 32 flatmap) stores keys in BEAM
term order via `Term: Ord` (`crates/dreamvm-term/src/term.rs:146`,
`pairs.sort_by(|a,b| a.0.cmp(&b.0))`). `AtomIndex::cmp`
(`crates/dreamvm-term/src/atom_index.rs:183`) delegates to
`erly_symbols::Atom`'s `Arc<str>` order = lexicographic UTF-8 == `erts_cmp_atoms`.
The > 32 HAMT encode arm sorts by the same `Term::cmp`
(`crates/dreamvm-etf/src/conv.rs:516-524`). So DREAM's `term_to_binary` emits
**canonical term order for every map**, which equals OTP's `[deterministic]`.

DREAM does NOT reproduce OTP's plain (atom-index / HAMT-hash) order. That is
correct and intentional:

- OTP plain atom-flatmap order is not reproducible OTP-to-OTP (atom indices
  vary), so it is unusable as a content address even in a pure-OTP cluster.
- Matching OTP plain would require forking erts's map hash + HAMT layout into
  `dreamvm-term` (which uses `imbl::HashMap`, an unrelated HAMT) and would make
  DREAM's output non-canonical -- strictly worse for the common case.
- OTP itself documents plain map order as unspecified; `[deterministic]` is the
  documented way to get a reproducible encoding, and DREAM matches it exactly.

The `deterministic` BIF option is parsed and validated (including the
`deterministic + local` mutual-exclusion, `external.c` `parse_t2b_opts`) and,
because DREAM's default is already canonical, is a correct no-op on output. This
is now locked by a test asserting `term_to_binary(M,[deterministic])` == the OTP
`[deterministic]` golden == the plain form.

## Interop (DREAM <-> OTP over distribution)

Map pair order on the wire is decode-agnostic: OTP's `dec_term` MAP_EXT arm
rebuilds and re-canonicalizes the map (`erts_validate_and_sort_flatmap`,
`external.c:5423`; hashmap insert), and DREAM's decoder rebuilds via
`SortedMap::new` (re-sort). Either VM reconstructs the same logical map from
either VM's byte order, so a mixed cluster interoperates regardless of order.
Round-trip is covered (`round_trip_map` in `dreamvm-bif-erlang`; codec
round-trips), and the `pg_cross_node_multiscope_diff` acceptance test already
exchanges real map payloads across a DREAM<->OTP (cbeam) boundary.

## Coverage added (all GREEN on `agent-slot-2`, no encoder change)

- `crates/dreamvm-etf/tests/term_to_binary_map_order.rs`:
  - `atom_ordering_prefix_and_length_matches_otp_deterministic` -- the
    `a<ab<abc<b` rule vs the OTP `[deterministic]` golden.
  - `atom_keyed_large_map_matches_otp_deterministic` -- a 40-entry atom HAMT vs
    the OTP `[deterministic]` golden (the atom + > 32 corner the v0.6 sweep
    missed).
- `crates/dreamvm-bif-erlang/src/term_to_binary.rs`:
  - `t2b_2_deterministic_matches_otp_canonical_map_order` -- the BIF-level
    `[deterministic]` option yields the OTP golden and equals the plain form.

Result: `dreamvm-etf` map-order suite 8/8, `dreamvm-bif-erlang` term_to_binary
suite 44/44.

## Performance

No encoder code changed, so no ETF-row perf delta. The HAMT encode arm does pay
one `sort_by` over already-canonical pairs (it re-derives term order from the
unordered `imbl::HashMap`) -- an inherent cost of the current unordered backing
store, folded into the etf row's existing 5.4x. Task #36 (Term-native codec)
can drop it by iterating an order-preserving map; noted there, out of scope
here.

## Breakthrough watch (other codec edges, OTP source open)

Spot-checked while in the codec; all already pinned by
`term_to_binary_otp_golden.rs`, no new divergence:

- bignum SMALL_BIG/LARGE_BIG across the 64-bit boundary -- covered.
- float NEW_FLOAT_EXT (tag 70) + legacy FLOAT_EXT (tag 99, minor_version 0) --
  covered.
- bitstring trailing bits BIT_BINARY_EXT (tag 77, e.g. `<<5:3>>` =>
  `[131,77,0,0,0,1,3,160]`) -- covered.
- COMPRESSED_EXT framing + size-fallback -- covered in `term_to_binary` BIF
  tests.

## Bottom line

Finding #2 is resolved as a non-bug via source verification and byte-match
proof. The real parity contract (`[deterministic]`) already holds; the flagged
"divergence" is against OTP's unspecified, non-reproducible plain order, which
DREAM correctly declines to imitate.
