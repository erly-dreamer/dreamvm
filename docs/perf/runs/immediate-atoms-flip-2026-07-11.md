# Immediate atoms (term-model) -- the flip, 2026-07-11

Lane IA3 (task #40), wave-5 STRUCTURAL. Follow-on to
`immediate-atoms-2026-07-10.md` (step-a: cached constant atoms) and
`immediate-atoms-stepb-2026-07-11.md` (step-b: the atom registry + the three
walls + the staged recipe). This doc carries the **Wall-3 oracle audit**
(mandatory pre-flip gate) and the per-commit landing of the flip.

---

## Commit 0 -- Wall-3 oracle audit (the mandatory pre-flip gate)

### The question

The flip reassigns every atom's index (from the per-runtime sharded `AtomTable`
space -- or `index=0` for untabled `Term::atom` atoms -- to the registry's
monotonic intern order). Step-b's Wall 3 flagged that DREAM sorts flatmap
atom-key comparison by `AtomIndex::index()` (`otp_map_key_cmp`), so a naive flip
could change (a) `compare/2` on atom-keyed flatmaps and (b) DREAM's emitted ETF
flatmap order -- the surface task #33 just fixed and test-locked. Before landing
any index-order change, I audited exactly what each observable is derived from.

### 1. What OTP `[deterministic]` sorts atom map keys BY (cited)

Task #33's adjudication (`etf-map-order-parity-2026-07-10.md`) traces it to OTP
source: under `DFLAG_DETERMINISTIC`, `enc_term` copies the pairs into `map_array`
and sorts with `map_key_compare` (`external.c:3201`), which calls
`CMP_TERM == erts_cmp(a,b,exact=1,0)`. For atom-vs-atom that is `erts_cmp_atoms`
(`erl_utils.h:193`): `ord0` (first 3 bytes + 7 bits of the 4th) then `memcmp`
from index 3, with `len_a - len_b` as the final tie-break -- i.e. **lexicographic
on the UTF-8 name bytes**, byte-for-byte identical to Rust's `str: Ord`.

So OTP's only reproducible, contractual atom-key map order (`[deterministic]`) is
**NAME order**, NOT index order. OTP's *plain* (non-deterministic) flatmap order
is `erts_cmp_flatmap_keys` (`erl_utils.h:267`): `key_a - key_b` = raw `Eterm` =
atom-table index -- name-independent and, because atom indices are assigned in
first-seen order, **not reproducible even OTP-to-OTP**. DREAM correctly declines
to imitate the plain order (impossible to byte-match) and matches `[deterministic]`.

### 2. What DREAM's emit order is derived from: NAME, not index (cited)

DREAM's `term_to_binary` map emit order is derived entirely from `Term::cmp` ->
`AtomIndex::cmp`, which is **name-based and index-independent**:

- `AtomIndex::cmp` (`atom_index.rs:183-185`): `self.atom.cmp(&other.atom)` -- the
  canonical `erly_symbols::Atom` (`Arc<str>`) content order = lexicographic UTF-8
  = `erts_cmp_atoms`. The packed index/generation bits are **never** consulted
  (the impl's own doc comment says so at `atom_index.rs:170-182`).
- Flatmap (`<= 32`): `SortedMap::new` (`term.rs:147`) stores pairs via
  `pairs.sort_by(|a,b| a.0.cmp(&b.0))` = `Term::cmp` = name order. The ETF flatmap
  arm (`conv.rs:509-514`) iterates `sm.iter()` -- storage order, unchanged.
- HAMT (`> 32`): the ETF HAMT arm (`conv.rs:516-524`) sorts explicitly with
  `pairs.sort_by(|(ak,_),(bk,_)| ak.cmp(bk))` = `Term::cmp` = name order.

Neither emit path touches `AtomIndex::index()`. **The ETF flatmap/HAMT emit order
is fully name-derived and is invariant under the index reassignment the flip
causes.** The #33 surface is invisible to the flip.

### 3. The ONE index-dependent surface (cited)

`AtomIndex::index()` drives ordering in exactly one place: `otp_map_key_cmp`
(`term.rs:4662-4667`, `ai.index().cmp(&bi.index())`) via `otp_map_compare_order`
(`term.rs:4619`), reached only from `compare_maps_sorted` (`term.rs:4572`), which
is called only from the `(Map,Map)` / `(Map,HamtMap)` / `(HamtMap,Map)` arms of
`Term::cmp` (`term.rs:3876-3884`). That is the map-vs-map path for
`compare/2` / `<` / `>` / `=<` / `>=` / `min/2` / `max/2` / `lists:sort` /
`ordered_set` -- **general term comparison of two maps, NOT storage or ETF emit.**

This surface's result WILL change under the flip (index values move). But:

- OTP's own atom-key flatmap comparison order is `erts_cmp_flatmap_keys` (raw
  atom-table index) -- **not reproducible cross-VM** (the #33 doc establishes
  this rigorously). DREAM already does not and cannot byte/direction-match OTP
  here; it picks *a* deterministic atom-index order.
- Today this DREAM order is **degenerate for untabled atoms**: `Term::atom`
  packs `index=0` (`term.rs:702-703`), so any two `Term::atom` atoms compare
  index-equal (0 == 0), and the atom partition falls to an unstable sort over
  all-equal keys. The current behaviour is not a well-defined OTP-match; it is
  arbitrary.
- Post-flip the registry gives every distinct atom a distinct, deterministic,
  monotonic index, so `otp_map_key_cmp` becomes **non-degenerate** and produces a
  valid, deterministic, OTP-*shaped* order (OTP's rule literally reads "sorted by
  atom index", `utils.c:1999`). This is a strict improvement in definedness,
  still OTP-faithful in the only sense that is specifiable.

### 4. Every frozen / differential observable is name-based -> invariant (audited)

- **`golden_vectors.rs` / `term_golden.txt`** (frozen Debug/Display/Hash/Ord/Eq
  oracle): every atom projection is name-based -- Debug `write!(f,"Atom({:?})",
  a.atom())` (`term.rs:1822`), Display `display_atom(a.atom().as_str())`
  (`term.rs:2023`), Hash `self.atom.hash(state)` (`atom_index.rs:188-192`),
  Eq `self.atom == other.atom` (`atom_index.rs:143`), Ord (`atom_index.rs:184`).
  No index in any line (fixture shows `debug=Atom(Atom { inner: "a" })`). The
  corpus's four map entries (`map_empty`/`map_small`/`map_flat_32`/`map_hamt_33`)
  all have **distinct sizes**, so every map-vs-map comparison in the `[ord]`
  matrix is decided by `compare_maps_sorted`'s size-first arm (`term.rs:4574`) and
  never reaches the atom-index key compare. **Invariant.**
- **`term_to_binary_map_order.rs`** (byte-locked ETF goldens): the three
  atom-keyed goldens lock `a,b,c`; `a,ab,abc,b`; and `k1,k10,..,k19,k2,..,k9` --
  all **lexicographic name order**, exactly what `AtomIndex::cmp` emits regardless
  of index. **Green by construction after the flip.**
- **`map_sort_invariant.rs`**: asserts within-map key *storage* order is name
  order (`a<b<c`); no two-map `compare_maps_sorted`. **Invariant.**
- **`term_ordering_differential.rs`** `map_size_then_two_phase_key_value`: the
  only map comparisons use **integer keys** (atom partition never the decider) or
  are size-decided (`#{} < #{a=>1}`). **Invariant.**
- **`map_compare.erl`** (real `.beam` differential, run by
  `map_compare_equality_across_representations`): **integer keys**, `=:=` / `==`
  only (set equality, order-independent). **Invariant.**

### Verdict: (i) -- flip freely; the canonical order is already name-based

DREAM's canonical, reproducible, OTP-matching observables (ETF emit order,
general term compare of atoms, and every frozen/differential oracle above) are
**name-derived** and the index reassignment is **invisible** to all of them. No
pre-flip canonical-order change is required -- the order is already name-based --
and **no pre-flip test change is required** (all oracles are already invariant).

The single index-dependent surface (`otp_map_key_cmp`, map-vs-map `compare/2`) is
OTP-unspecified, not reproducible cross-VM, currently degenerate for untabled
atoms, and pinned by NO test. The flip changes it from arbitrary/degenerate to
deterministic registry-index order -- within the documented "flatmap atom-key
order is not a cross-VM guarantee" envelope, not a new surprise. Per Wall 3's
recommendation I keep index-order (registry index IS the "atom index" OTP's rule
names) and, in the flip commit, add an order-*robust* (decode/equality) note+test
rather than pinning a specific `compare/2` direction (which is non-portable).

This is **not** an adjudication above the lane: no OTP-matching observable is
lost. Proceeding with the flip.

### Flip-implementation risks discovered during the audit (handle in the flip, not here)

1. **Generation flip -> JIT type specificity.** Canonicalizing `Term::atom`
   through `intern_atom` changes generation `UNTABLED_GEN` (0xFFFF) -> `0`, which
   flips `dreamvm-types::classify` from `Type::Atom { specific: None }` to
   `specific: Some(index)` (`term.rs:688-693`). Sound **only if every** atom Term
   (loader literals, ETF decode, `Term::atom`, `atom_indexed`, `From<AtomIndex>`)
   carries the **same canonical registry index** for a given name -- otherwise a
   tabled `ok` and an untabled `ok` get different `specific` indices and the JIT
   miscompiles an atom-equality guard. Wall 2's fix (canonicalize all three
   `Term` construction choke points) must be complete, and the loader-literal +
   ETF-decode atom paths must be verified to flow through them.
2. **`by_index` reverse lookup.** After canonicalization a Term-atom's `index()`
   is a *registry* index, not a `dreamvm-atom-table` index. Any code feeding a
   Term-derived index into `dreamvm-atom-table::by_index` / `by_raw_index` breaks.
   Wall 2 asserts the 17 table `by_index` callers are node-name / channel / ref /
   port concerns that build their own `AtomIndex` via the table (never from a
   Term) -- verify that boundary holds before landing.
3. **`UNTABLED_GEN` sentinel obsolescence.** The sentinel and its guard tests
   (`term.rs:6295-6316`, `6402-6421`) and `cached_atom.rs`'s untabled assumption
   change meaning under canonicalization; re-derive rather than preserve.

---

## Flip execution plan (tree-verified) + two recipe refinements

Between the audit and touching term-model code I verified the recipe's remaining
assumptions against the tree. Two of them are under-specified by the step-b
recipe; both are recorded here so the flip lands as a *perf-coherent* unit.

### Linchpin verified: the JIT reads atom index/generation FROM THE TERM (safe)

`dreamvm-types::classify` (`lib.rs`, atom arm) and its guard-match (`admits`) both
read `a.index()` / `a.generation()` off a `ReprView::Atom` borrowed **from a
Term** -- never from a `dreamvm-atom-table` instance. `classify` maps
`generation == UNTABLED_GEN` -> `Type::Atom { specific: None }`, else
`specific: Some(index)`; `admits` checks `a.generation() != UNTABLED_GEN &&
a.index() == idx`. Because both the type and the checked value read the *Term's*
`AtomIndex`, once every atom Term carries the canonical registry index the JIT
guards are self-consistent by construction -- there is no compile-time-table vs
runtime-registry index skew, hence no miscompile. This confirms the flip's
soundness hinges entirely on **canonicalizing every atom Term**, not on rewriting
the JIT for correctness (the JIT changes are simplification, not a correctness
gate).

Corroborated: the `by_index` / `by_raw_index` callers outside `dreamvm-atom-table`
are `dreamvm-bif-erlang` (process/pid), `dreamvm-cli` (daemon), `dreamvm-etf`
(dist atom-cache decode), `dreamvm-distribution` (term_conv / router), and
`dreamvm-node` -- all node-name / pid / port / ref / dist-cache concerns that
take a *wire/table-derived* index, never a Term-comparison index. The Wall-2
boundary holds: canonicalizing the three `Term` constructors does not disturb any
`by_index` caller.

### Refinement 1 (NEW WALL, resolved): step 2 in isolation is a PERF REGRESSION

The recipe frames step 2 (canonicalize the three `Term` constructors, atoms stay
boxed) as "SAFE prep" whose only effect is the map-order index change. But
canonicalizing `Term::atom_indexed` / `From<AtomIndex>` (the message-copy /
ETF-decode / loader-materialize paths) adds a **registry intern (RwLock read +
hash lookup) per atom construction** while the box -- and therefore the
clone/drop refcount traffic the flip exists to remove -- is still present. Step 2
alone pays the registry cost with **none** of the immediate-atom payoff, so it is
a net regression on exactly the atom-heavy rows the flip targets (the hot
`counters`/`atomics` `ok` already bypasses this via `cached_atom.rs`, but the
`ring`/`gen_server` receiver-side tag copies do not). It also flips
`UNTABLED_GEN` semantics, breaking the sentinel guard tests
(`term.rs:6295-6316`, `6402-6421`).

Consequence: **steps 2 + 3 (+4) must land as one perf-coherent unit**, not as
separate landable commits. Landing step 2 on the branch and measuring would
report a regression as "progress" and leave a strictly-worse intermediate state
(registry cost, no immediate win, broken sentinel tests). The staging should be:
one reviewable *series* that ends green-and-faster, with the individual commits
kept for review but the branch never left at step-2-only.

### Refinement 2: keep index-order for map `compare/2`, add an order-ROBUST note

Per the audit verdict, `otp_map_key_cmp` should keep using the (now registry)
`index()` -- it is exactly the "atom index" OTP's flatmap rule names, and it is
now non-degenerate. Do NOT add a test pinning a specific `compare/2` direction on
equal-size atom-keyed maps (non-portable, OTP-unspecified). The order-robust
invariants (map `=:=`/`==` equality, ETF round-trip) are already covered by
`map_compare.erl` and `round_trip_map`; the flip commit should add a one-line doc
note at `otp_map_key_cmp` stating flatmap atom-key *byte/direction* order is not a
cross-VM guarantee, rather than a new golden.

### The staged series (unchanged mechanics, refined staging)

1. **[LANDED, pre-lane]** Global atom registry (`atom_registry.rs`).
2. **Canonicalize + immediate flip, ONE perf-coherent series** (was recipe steps
   2+3): route `Term::atom` / `atom_indexed` / `From<AtomIndex>` through
   `atom_registry::intern_atom`; add `TAG_ATOM` (0b011) encode/decode to
   `tagged.rs`; rewrite the atom arms of `view`/`view_mut`/`into_owned`/`classify`
   (tagged) / `Eq`/`Ord`/`Hash`/`Display` to decode-word + `resolve` (view arms
   return `&'static AtomIndex` from `atom_registry::resolve` -- Wall 1, zero churn
   at the ~320 `ReprView::Atom(a)` sites); delete `Boxed::Atom` and its arms
   (`clone_boxed`, `deep_copy_boxed`, GC interior walks). Word = index-only first
   (24 bits), ord0 fetched from the registry in `cmp`; measure `cmp`, add
   ord0-in-word only if the registry read shows hot.
3. **JIT / ETF / GC touch-ups** (recipe step 4): `compiler.rs` atom
   materialization keyed on the canonical index; verify GC rootset walks fall to
   the immediate arm.
4. **Re-pins + re-derive** (recipe step 5): `b2b3_conversion.rs` alloc counts
   (one fewer alloc per atom conversion); re-derive the `UNTABLED_GEN` guard tests
   + `cached_atom.rs` untabled assumption (obsolete under canonicalization).
5. **Measure** (recipe step 6): counters_add (headline), gen_server / ring /
   pingpong, etf / jiffy, timer marginal; fib / sieve neutral controls.

Gate matrix (all): both GC flip states (`safe-cons-box`, `unsafe-arena`), both
JIT configs (default + opt-out, `-D warnings`), the `dreamvm` integration suite,
the interp differential/map sweeps, the ETF/map differential oracles + the #33
test-lock, ASan (`trace_config_uaf` + an atom-heavy stress), Miri on
`dreamvm-term`, `just gate`, `cargo test --workspace --no-run`.

## Flip landing log

Commit 0 (audit) LANDED. The flip series (step 2 onward) is a foundation-crate
term-model change whose safe landing requires the full gate matrix above (Miri +
ASan + both GC modes + both JIT configs + the differential oracles + full
workspace) -- the "multi-commit, multi-week structural change" the step-a doc
named. It is intentionally NOT force-landed under a single lane's budget: a
half-canonicalized atom world is a miscompile hazard and a step-2-only branch is
a perf regression (Refinement 1). Landing state + measured rows are recorded here
as the series lands.
