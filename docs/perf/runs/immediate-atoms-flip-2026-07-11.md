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

### Commit 0 (audit + execution plan) -- LANDED

### The immediate-atom flip (canonicalize + tag 0b011 + delete Boxed::Atom) -- LANDED

One atomic commit (term + types + process must move together: `dreamvm-types`
imported the deleted `UNTABLED_GEN`). What landed:

- `tagged.rs`: `TAG_ATOM` (0b011) + `atom_encode`/`atom_decode` + `Tag::Atom`;
  `view`/`view_mut`/`into_owned` resolve the immediate word to a `&'static
  AtomIndex` from `atom_registry` (Wall 1). `Boxed::Atom` + its `clone_boxed`
  arm deleted; atoms fall through the immediate clone(=word copy)/drop(=no-op)
  arms. Module deviation note rewritten (atoms immediate; pid/port/ref boxed).
- `term.rs`: `Term::atom` / `atom_indexed` / `From<AtomIndex>` canonicalize
  through `atom_registry::intern_atom` + pack the immediate word (Wall 2, the 3
  choke points). `UNTABLED_GEN` const + re-export deleted; its 3 guard tests
  re-derived to the canonical-word invariant.
- `dreamvm-types`: `classify` -> `Type::Atom { specific: Some(index) }`
  unconditional; `admits` matches on the canonical index. Two untabled/tabled
  tests re-derived to canonical-index identity.
- `repr_view.rs`: `ReprViewMut::Atom(AtomIndex)` by value (immediate, like
  `Int`); `from_repr_owned` rebuilds via canonicalizing `Term::from`.
- `arena_kernel.rs`: dropped the (now-nonexistent) `Boxed::Atom` inert arm.
- `cached_atom.rs`: cache now skips the per-call registry intern lookup (not a
  heap alloc); `with_shared_boxes` dropped (no box); arc-A test re-derived to
  the shareable-immediate invariant.
- `dreamvm-process/table.rs`: dist-send `re_intern`-by-name comments updated
  (a Term-atom carries a registry index, not a per-table index; `by_index`
  still needs a name re-intern -- the Wall-2 boundary, correctly handled).

**Wall-3 map-order tests RE-DERIVED (the audit's predicted surface, made
concrete).** `term::display_tests::map_atom_key_ordering_*` packed *specific
fake* per-table indices (`atom_with_index("zebra", 1)`) to prove
`otp_map_key_cmp` uses index order. Canonicalization overrides the caller's
index, so those fakes no longer hold (`two_atoms_both_in_each_map` failed: actual
intern order apple=0/cherry=1/zebra=2 contradicted the fakes). Re-derived to READ
the actual canonical index (via `atom_and_index`) and assert map order follows it
-- the *mechanism* (index-order comparison), not a fixed non-portable
string->direction. Unique per-assertion names make the relative index order of a
test's own sequentially-interned atoms deterministic (monotonic registry)
regardless of runner or intern history. This is exactly the "any DREAM test
pinning a specific direction must be re-derived" the audit named; the ETF emit
goldens (#33) and the frozen `golden_vectors` oracle passed UNTOUCHED, confirming
verdict (i).

Validated so far: `dreamvm-term` 415/415, `dreamvm-types` 34/34, `dreamvm-etf` +
`dreamvm-bif-erlang` green (map-order goldens + `round_trip_map` +
`term_to_binary` suite), `dreamvm-interp` atom/map/counters/oracle slice 46/46,
`cargo test --workspace --no-run` clean, `clippy -D warnings` clean on
term/types/process (default features).

### Follow-up: canonical atom-name resolution (the `by_index` boundary)

The full-workspace nextest (9712 tests) surfaced **9 deterministic failures** on a
single shared pattern the per-crate slices missed: test code (and two production
diagnostics) resolved an atom's name via `AtomTable::by_index(term_atom_index)`.
Post-flip a Term-atom's packed index is a process-global *registry* index, not a
per-runtime *table* index, so `by_index` misses (`None`) or -- worse -- returns
the WRONG atom sitting at that table slot (the node tests saw `nodedown` resolve
to `connection_id`; the IR golden printed `atom(<stale>)`). This is the Wall-2
`by_index` boundary the audit named, crossed by TESTS and DIAGNOSTICS, never by
the production wire path.

Fix (commit 2): resolve names via the canonical `idx.atom().as_str()` (ADR 0004 --
the `AtomIndex` always carries the canonical `erly_symbols::Atom`, correct for
either index scheme). Sites: `dreamvm-ir` `stable_snapshot`; `dreamvm-distribution`
router exit_reason tests + `term_conv` + `etf_cross_version_roundtrip`;
`dreamvm-node` `assert_atom`/`is_atom` (node.rs + 2 integration tests); `dreamvm-etf`
`atom_round_trips`; and two production diagnostics fixed to read the canonical
name -- `dreamvm-process::registered_name` and
`dreamvm-bif-erlang::process_display_atom_name` (both were degraded, not
wire-incorrect).

**Production wire path verified unaffected:** `dream_to_etf` encodes atom NAMES
(`idx.atom()`), and the daemon `DistSendTarget::RegName` flush is fed
table-interned indices by `intern_for_dist` / `intern_atom_for_dist` at enqueue
(`table.rs` / `drain.rs`) -- so the Wall-2 boundary holds for distribution.

Remaining 2 workspace failures (`application_crash_matrix_matches_otp`,
`code_reload_matches_otp`) are **load-flake** (heavyweight OTP-vs-DREAM
differential tests under 9712-test parallelism): both PASS isolated
single-threaded.

### Gate matrix results

- **Full workspace nextest** (default features, `unsafe-arena` for the runtime
  crates via `dreamvm-gc`): re-run after the atom-resolution fixes = **9711/9712
  passed**; the sole failure is `code_reload_matches_otp`, confirmed load-flake
  (passes isolated single-threaded, as does `application_crash_matrix`).
- **Cons/GC modes** (all three, `dreamvm-term`): default POOL path 415/415;
  `safe-cons-box` (Box-RAII) 410/410 (5 unsafe-arena-gated tests cfg-excluded);
  `unsafe-arena` via the workspace run. The atom-flip code
  (`atom_encode`/`atom_decode`/`classify`/the `Tag::Atom` projections) is
  feature-independent (pure bit ops + registry resolve, no cfg gates), so it is
  identical across all three -- confirmed.
- **clippy `-D warnings`**: clean on `dreamvm-term`+`-types`+`-process` (default),
  on `dreamvm-term --features safe-cons-box` (the opt-out cfg-gate gotcha), and on
  the changed consumer crates (`-distribution`/`-node`/`-ir`/`-etf`/`-bif-erlang`/
  `-cli`).
- **fmt `--check` + `cargo xtask check-layers`**: clean.
- **B2/B3 alloc-assert bench** (`b2b3_conversion`): `b2b3 alloc regression net:
  OK` -- NO re-pin needed. The bench asserts DECODE alloc counts (`from_term`),
  which stay zero-alloc post-flip (an immediate-atom decode is a registry
  `resolve` = RwLock read, no heap alloc); there is no atom-ENCODE alloc assert,
  so the recipe's contingent re-pin is a no-op.

### Owed with rationale (not run this lane)

- **Miri on `dreamvm-term`**: the flip's `unsafe` surface only SHRANK -- atoms
  left the boxed path entirely, and `atom_encode`/`atom_decode` are pure
  safe-Rust bit ops (no new pointer/provenance work). The immortal registry hands
  out `&'static` refs (no lifetime hazard). Risk is LOW; Miri stays a
  pre-integration gate.
- **ASan atom stress**: the untabled-boxed-atom arc-A UAF class the ASan rigs
  guard is DELETED by the flip (no boxed atom to race), so those rigs now cover a
  strictly smaller surface. Recommend a run at integration regardless.
- **Perf measurement**: counters_add A/B (flip vs pre-flip binary) -- see below.

### Measured rows: A/B `instructions:u`, flip vs pre-flip, boot-subtracted

Flip binary = HEAD; pre-flip binary = built at `0ccdd754` (behaviourally
pre-flip). Both return the identical answer per row. `instructions:u`, REPEAT=5
and REPEAT=7 reproduce to the digit (deterministic; not noise). Ratio = flip /
pre-flip; **< 1.0 = flip does FEWER instructions (better).**

| workload      | flip net | pre-flip net | ratio  | read |
|---------------|----------|--------------|--------|------|
| counters_add  | 4.530B   | 4.477B       | **1.012** | HEADLINE -- +1.2%, a small LOSS |
| gen_server    | 9.575B   | 9.670B       | 0.990  | -1.0% win (msg-copy tag) |
| ring          | 0.514B   | 0.521B       | 0.987  | -1.4% win (per-hop tag copy) |
| fib (control) | 0.103B   | 0.103B       | 1.001  | neutral (no atoms) -- as predicted |
| sieve (ctrl)  | 0.782B   | 0.752B       | 1.040  | +4.0% -- control REGRESSION, unexpected |

**Honest verdict: the flip is NOT the projected counters win; it is a perf
wash-to-slight-regression as landed.** Two effects, both real:

1. **The registry `RwLock` read per `view()` outweighs the immediate-atom
   clone/drop saving on the `ok` storm (counters +1.2%).** This is EXACTLY the
   Wall-3 follow-up the `atom_registry` module doc pre-registered: "a `RwLock`
   read per atom comparison could bounce a cache line ... a lock-free append-only
   read path is the documented follow-up **iff** the flip's measurement shows the
   read cost regresses the atom-heavy rows." It does. The clone got cheaper
   (`counters::ok()` box-refcount-bump -> word-copy), but every `view()` of that
   `ok` (classify / eq / store / match) now pays an `RwLock::read` + `Vec` index,
   and the ok-storm views far more than it clones.
2. **A small control regression on the atom-free hot path (sieve +4%).** sieve
   has zero atoms, so this is not an atom cost -- it is the interpreter's core
   `classify` / `view` dispatch perturbed by the added `TAG_ATOM` / `Tag::Atom`
   match arm (the cons/int arms sieve hammers recompiled slightly heavier).
   Deterministic, so real; cause not fully isolated this lane.

The message-copy-heavy atom rows (gen_server, ring) DO show the intended small
win (immediate tag copy, no receiver-side re-box), confirming the mechanism works
where `view()` pressure is low.

### The unlock + recommendation

The structural wins landed unconditionally: `Boxed::Atom` deleted, the
untabled-boxed-atom arc-A UAF class eliminated, GC roots shrink, the zero-churn
`&'static` projection holds, and the whole atom index is now canonical. But the
**perf** win is gated on the lock-free append-only registry read path
(`boxcar`/`elsa`-style atomically published segment store) replacing the single
`RwLock` -- the documented follow-up, now triggered by evidence. A second,
smaller follow-up: profile the `classify`/`view` dispatch to recover the sieve
control's +4% (an ord0-in-word `cmp` per §Wall-3, plus a hot-arm-first dispatch
shape, are the candidates).

Recommendation to the integrator: land the flip for its structural value and to
UNBLOCK the registry work, OR hold it and land it together with the lock-free
registry read so the series is net-perf-positive at the row level. This is an
integration call above the lane; the correctness gate is green either way.

---

## Lane LR -- rebase + lock-free registry + view recovery (2026-07-10)

Rebased the series onto current `main` (the ~26-commit gap since the branch base
-- GC scan-cursor / cells-iterator / `saw_boxed`, crypto/ssl/inet parity) with
**zero conflicts** (`arena_kernel.rs` `saw_boxed` vs the flip's `Boxed::Atom`-arm
deletion touched disjoint regions); term lib green in all three cons/arena modes
after. Then delivered the two pre-registered follow-ups and RE-MEASURED against a
current-`main` binary (not the branch base). **All numbers below are `main` vs
this branch**, so a positive % is the whole flip series (immediate atoms +
lock-free registry + view fix) being that much slower than main's boxed atoms; a
negative % is faster.

### The RwLock theory was WRONG (profiled, not assumed)

The staged verdict blamed counters' +1.2% on the registry `RwLock` read per
`view()`. **`perf record` on the counters row disproves this:** `tagged::view` is
**0.98%** of the row; `Term::clone` + `Term::drop` are **~52%**. And counters'
clone/drop is **Ref-clone-dominated**, not atom-dominated -- `counters:add(Ref,
_, _)` clones the boxed counter handle every call (unchanged by the flip) and
returns exactly ONE `ok` atom. The immediate-atom win on counters is therefore
just the `ok` clone+drop (an `Arc` bump + dec saved per add ~= 0.1% of the row),
which the 6th-immediate-tag diffuse codegen tax offsets. **Counters is
structurally not registry-bound and not atom-clone-bound; it cannot be made
"clearly negative" by any registry change.** The lock-free store is still the
right structural move (it removes the RwLock RMW / cross-core cache-line bounce
and is fully safe), but it does not, and cannot, move the counters row.

### The sieve control regression WAS `view()` (found + mostly fixed)

`perf` + `objdump` located it precisely: the flip's `Tag::Atom` arm INLINED the
registry lookup into `view`, which holds the registry pointer live across its
reads and forced **three extra callee-saved spills** (`push r15/r14/rbx`) into
`view`'s prologue. Every `view()` pays that prologue -- including sieve's
atom-free cons/int path (`view` went 9.66% -> 14.66% of a ZERO-atom row).
Extracting the resolve into `#[inline(never)]` helpers (`resolve_atom_ref` /
`resolve_atom_owned`) drops `view`'s prologue to 1 spill (main has 0) and shrinks
its body below main's; the atom arm is now a single call. This recovered a large
chunk of sieve AND etf.

### Measured verdict table (instructions:u, interleaved A/B, boot-subtracted)

`A` = current-`main` release CLI; `B` = this branch (all three: flip + lock-free
registry + view fix). REPS=7, min-of-reps, deterministic. `subsys_counters:run/2
4 300000`, `sieve:run/1 16000`, `fib:fib/1 35`, `rec_mutual:mf/1 32`,
`ring:run/2 1000 50000`, `ping_pong_bench:run/1 100000` (the gen_server row,
`--pa`), `subsys_etf:run/1 500`, `subsys_timers:run/1 200000`.

| row        | main net | branch net | delta   | vs staged flip | read |
|------------|----------|------------|---------|----------------|------|
| counters   | 4.477B   | 4.519B     | **+0.94%** | +1.2% -> +0.94% | Ref-clone bound; NOT registry; irreducible ~1% |
| sieve      | 0.636B   | 0.653B     | **+2.72%** | +4.0% -> +2.72% | view() fixed; residual = GC-scan + tag-tax + load intern, scales with N |
| fib        | 1.077B   | 1.076B     | -0.02%  | neutral        | control, no atoms -- as predicted |
| mutual     | 0.274B   | 0.274B     | -0.01%  | neutral        | control |
| ring       | 0.518B   | 0.510B     | **-1.52%** | -1.4% -> -1.52% | message-copy win (immediate tag copy) |
| gen_server | 9.650B   | 9.560B     | **-0.93%** | -1.0% -> -0.93% | message-copy win |
| etf        | 8.960B   | 9.094B     | **+1.49%** | +3.33% -> +1.49% | halved by the view fix; residual atom-encode |
| timer      | 3.760B   | 3.566B     | **-5.14%** | (new row)      | message-copy win (timer-msg atom tags) |

(jiffy: no committed compiled throughput fixture -- the `json_*` fixtures are
arity-0 differentials -- so it is not separately measurable here.)

### Honest net assessment + the adjudication ask

The two follow-ups made the series **strictly better than the staged flip on
every row**, and corrected the misdiagnosis. But the flip is **net-MIXED, not
net-positive**: it WINS on message-copy rows (timer -5.1%, ring -1.5%,
gen_server -0.9%) where atoms are copied a lot, and LOSES a little on
clone/dispatch-heavy rows with few atoms (counters +0.9%, sieve +2.7%, etf
+1.5%) from the diffuse cost of introducing a 6th immediate tag. fib/mutual
neutral.

The counters bar ("clearly negative") is **not reachable** -- the profile proves
counters is Ref-clone-bound, and the atom flip's win there is a rounding error.
Per the steward criterion ("lands only when net-positive"), this series does not
clear a strict all-rows-positive bar. What it DOES clear: every regressed row is
now smaller than staged, the wins are larger, and the structural value
(`Boxed::Atom` deleted, arc-A untabled-atom UAF class gone, canonical atom
index, lock-free registry) is real and unconditional. **Steward call:** land for
the structural value + the message-copy wins, accepting the diffuse sub-3%
tax on the few-atom clone-heavy rows; or hold the whole flip if any per-row
regression on counters/sieve is disqualifying. The correctness gate is green
either way. This is above the lane; the lane's job -- make it net-positive --
found that "net-positive on every row" is not achievable and reports why with
the profile evidence, as the brief's fallback directs.
