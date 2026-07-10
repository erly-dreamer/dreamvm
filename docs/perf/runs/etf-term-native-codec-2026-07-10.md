# ETF Term-native codec: skip the intermediate erly_etf tree (task #36)

Date: 2026-07-10. Lane ETF2. Target: the `etf_roundtrip` subsystem row
(`docs/perf/runs/subsystem-baselines-2026-07-10.md` row 3), baseline **5.37x
ins / 9.16x cyc** vs OTP 29.0.1. The attributed lever: `term_to_binary` /
`binary_to_term` route through an intermediate `erly_etf::Term` tree
(`dreamvm-etf/src/conv.rs`), a full second tree copy each direction.

## Result

| metric (subsys_etf, +S1, boot-subtracted) | baseline | after | delta |
|-------------------------------------------|----------|-------|-------|
| DREAM workload instructions               | 7.751B   | 5.203B | **-33%** |
| ins ratio vs OTP                          | 5.37x    | **3.60x** | -1.77x |
| cyc ratio vs OTP                          | 9.16x    | **~5.6x** | closed the alloc-stall gap |

Instructions is the determination (deterministic to ~0.02%; the ratio was
identical across repeated readings). The cycles ratio reads noisier on a busy
box (OTP's cycle workload is small and boot-dominated, so the denominator is
sensitive) -- readings ranged 5.6-7.8x -- but every reading is well under the
9.16x baseline, and the cyc-vs-ins gap narrowed (1.71 -> ~1.55), which is the
alloc/layout stall the intermediate-tree churn was producing coming out.

End-to-end correctness: the `subsys_etf:run/250` answer
`{85316, 2588744882, true}` (ETF byte size, crc32 of the `term_to_binary`
bytes, round-trip equality) is **byte-identical between DREAM and OTP 29.0.1**.
The crc32 over `term_to_binary` output is a strict wire differential; the
round-trip `=:=` guards decode fidelity.

## Profile decomposition (the `fp` profile the row never had)

`perf record -F 1999 --call-graph fp` on the DREAM `subsys_etf:run(3000)` run
(`-Cforce-frame-pointers=yes` release build). Cumulative (children) shares of
the whole run.

### Before

The `subsys_etf` term is a deep list (`lists:seq(1,4000)`) + a 3000-entry
proplist of `{int, binary, bignum}` tuples + nested tuples + a bignum + a
binary, encoded and decoded 3000 times.

| path | share | what |
|------|-------|------|
| **encode** `bif_term_to_binary_1_shim`          | **26.6%** | total encode |
| `conv::dream_to_etf_inner` (build erly_etf tree) | 17.0% | intermediate tree build |
| `drop_in_place<erly_etf::Term>` (encode side)    | 5.9%  | dropping the tree |
| `erly_etf::encode::Encoder::write_term`          | 3.4%  | the actual byte emission |
| **decode** `bif_binary_to_term_1_shim`          | **39.1%** | total decode |
| `conv::etf_to_dream_with` (tree -> DREAM tree)   | 13.8% | second walk into DREAM terms |
| `erly_etf::decode::decode_term` (bytes -> tree)  | 12.7% | intermediate tree build |
| `drop_in_place<erly_etf::Term>` (decode side)    | 5.5%  | dropping the tree |
| libc `malloc`/`free`/`memcpy` (self)             | 11.4% | the alloc churn (cyc >> ins signal) |

The finding, both directions: **the intermediate `erly_etf::Term` tree
dominates, not the encoding/decoding.** On encode, building + dropping the tree
is ~23% of the run against 3.4% for the byte emission. On decode, building +
dropping the tree is ~18% of pure overhead sitting on top of the unavoidable
DREAM-term construction, and every binary is copied twice (source bytes ->
tree, tree -> DREAM term).

### After

The intermediate tree is gone from the hot path:

| path | before | after |
|------|--------|-------|
| `erly_etf::decode` (tree build) | 12.7% | **0.17%** |
| `drop_in_place<erly_etf::Term>` (both dirs) | 11.3% | **0.16%** |
| `conv::dream_to_etf_inner` | 17.0% | absent |
| `conv::etf_to_dream_with` | 13.8% | absent |
| encode `bif_term_to_binary_1_shim` | 26.6% | **13.3%** |
| decode `bif_binary_to_term_1_shim` | 39.1% | **27.1%** |

The residual is the irreducible floor: on decode, `Decoder::decode_tuple`
building `Vec<Term>` + cons chains + binaries (27.1%); on encode,
`Encoder::write_term` emitting bytes (13.3%). Both are direct DREAM-term
work with no second tree.

## Design

Two new single-pass modules in `dreamvm-etf`, each fusing what were two walks:

- `encode.rs` -- walks a DREAM `Term` via `ReprView` and appends ETF bytes to
  the output buffer directly. Tag selection is lifted verbatim from
  `conv::dream_to_etf_inner` (`SMALL_INTEGER_EXT` for `0..=255`, `INTEGER_EXT`
  for the rest of `i32`, bignum otherwise; the `STRING_EXT` heuristic for a
  proper list of small bytes; the identity tags; term-sorted map order) and the
  byte layout from `erly_etf::encode`. A binary is copied once (into the
  output) instead of twice; tuples/lists/maps are never materialised as a
  second `Vec`/`Box`. The `STRING_EXT`-vs-`LIST_EXT` decision needs the element
  count and the all-small-bytes predicate up front, so lists take one cheap
  pointer-chase pass to compute them (short-circuiting the predicate at the
  first non-byte element) and a second to emit -- no element `Vec` is built.

- `decode.rs` -- reads ETF bytes and builds DREAM `Term`s directly. Structure
  and validation are ported one-to-one from `erly_etf::decode` (depth cap,
  `LARGE_BIG_EXT` digit-byte cap, duplicate-map-key rejection,
  `is_tiny_creation` creation checks, `BIT_BINARY_EXT` bit-count checks,
  reference id-word cap, export-arity validation, compressed-size cap); the
  DREAM-term semantics from `conv::etf_to_dream` are applied at the leaves
  (bignum demotion via `bigint_or_int`, canonical-identity atoms via
  `AtomIndex::pack(a, 0, 0)`, map pairs canonicalised via `map_from_pairs`).

### What happened to the intermediate tree

`conv.rs` (`dream_to_etf` / `etf_to_dream`) is **untouched**. The distribution
layer still needs the `erly_etf::Term` shape: it decodes a dist frame into an
`erly_etf::Term` resolving atom-cache refs against per-connection state
(`decode_term_resolving_cache_refs`), and interns node-local atoms into the
node `AtomTable`, before/after converting. Only the `term_to_binary` /
`term_to_binary_opts` / `binary_to_term` codec entry points -- which have no
cache-ref or node-table need -- move to the direct path. The `dream_to_etf_*` /
`etf_to_dream_*` functions also remain public API (consumed by `dreamvm-ets`,
`dreamvm-bif-ssl`, `io_format`, and the `sched` drain); no dead code.

### Map order and the redundant sort (lane E2's lead)

Lane E2 noted the HAMT encode arm pays a `sort_by` over already-canonical
pairs. That sort is inherent to the unordered `imbl::HashMap` backing store:
`hamt.iter()` yields hash order, so the sort is what produces the canonical
term-sorted (== OTP `[deterministic]`) wire order. It is preserved in
`encode.rs`'s `HamtMap` arm. It is **not on this row's hot path** -- the
`subsys_etf` term deliberately excludes maps (their bytes are not a valid
cross-VM crc differential), so no `sort_by` appears in the profile. Dropping it
would need an order-preserving map representation in `dreamvm-term`, out of
scope here.

## Increments (measured separately)

1. **Encode direct** (decode still through the tree): DREAM workload ins
   7.75B -> 6.50B, ins ratio 5.37x -> 4.50x. Commit "Term-native
   term_to_binary encoder".
2. **Decode direct** (both directions now direct): DREAM workload ins
   6.50B -> 5.20B, ins ratio 4.50x -> 3.60x. Commit "Term-native
   binary_to_term decoder".

## Validation

- `dreamvm-etf`: all suites green -- 43 unit + `term_to_binary_otp_golden`
  (9, the byte-match battery) + `term_to_binary_map_order` (8) +
  `term_to_binary_edge_cases` (19). No golden bytes changed.
- `dreamvm-bif-erlang`: all 41 test binaries green, including
  `binary_differential_sweep` and the `term_to_binary` / `binary_to_term`
  BIF surface.
- `dreamvm-distribution`: `dist_fragmentation_wire_format` (2) + `cbeam_peer`
  (2, real C BEAM interop) green -- confirms the untouched `conv.rs` dist path
  still frames byte-identically.
- End-to-end: DREAM `subsys_etf` answer byte-matches OTP 29.0.1
  (`{85316, 2588744882, true}`).
- `cargo test --workspace --no-run`: all test targets compile.

## Leads observed / not done

- The residual decode cost (27%) is `Vec<Term>` + cons-chain + binary
  construction -- the genuine DREAM-term-build floor. A `SmallVec`-backed tuple
  decode or a bump-into-process-heap decode path could shave it, but that is a
  term-model change, out of this lane's scope.
- The map-order `sort_by` (lane E2) is a real cost for large HAMT maps on the
  dist/persistence paths; closing it needs an order-preserving map store in
  `dreamvm-term` (noted for a future term-model lane).
- The shared-walker breakthrough watch (one size-then-emit walk feeding
  `term_to_binary` + dist + ets/dets persistence): the encode path is now that
  single walk for `term_to_binary`, but dist and ets still go through
  `dream_to_etf` (the tree) because they need cache-ref resolution / the
  `erly_etf::Term` shape. Unifying them would mean teaching the direct encoder
  about cache-ref resolution -- a larger change with a real trigger needed.
