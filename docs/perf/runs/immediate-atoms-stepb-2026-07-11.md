# Immediate atoms (term-model) -- step-b, 2026-07-11

Lane IA2 (task #40), wave-5 STRUCTURAL. This is the staged follow-on to
`immediate-atoms-2026-07-10.md` (step-a landed the 16 cached constant atoms;
this doc is step-b, the true immediate-atom flip design + the load-bearing
prerequisite built and validated).

## TL;DR / status

**CHECKPOINT, not the full flip.** I built and validated the load-bearing
prerequisite the step-a doc named as THE blocker -- the process-global,
immortal, monotonic **atom registry** (`crates/dreamvm-term/src/atom_registry.rs`,
committed, 8 tests incl. concurrent-canonicality + stable-address). I did **not**
flip atoms to the immediate `0b011` tag this lane, because a rigorous
code-grounded validation surfaced **three genuine design gaps the step-b design
under-specified**, one of which is a flat error in the design doc and is a
silent-BEAM-divergence risk on the exact ETF map-order surface task #33 just
fixed. Forcing the flip under those gaps risks the cardinal sin (silent BEAM
ordering divergence) on a surface the golden oracle alone may not catch. This
doc resolves all three gaps with concrete mechanisms and lays out the exact
staged commit sequence + gate matrix so the flip lands correctly next.

**No perf rows moved** -- the flip is not landed, so there is nothing to measure
yet. Being honest about that per the measurement discipline: the registry alone
banks no perf (it is prerequisite infra); the win arrives with the flip.

## What landed (committed, sound, zero behavior change)

`crates/dreamvm-term/src/atom_registry.rs` -- the process-global atom registry.

- **Canonical.** `intern(name) -> AtomIndex` returns one monotonic index per
  unique name, process-wide. This is the property immediate-atom `Eq` needs:
  index-equality `<=>` name-equality, so `Term::eq` for two atoms can be a bare
  word compare (OTP `am_X == am_Y`). Proven under 8-thread contention
  (`concurrent_interns_agree_on_the_canonical_index`).
- **Immortal + monotonic.** No recycling, no generation/ABA -- an immediate word
  needs no generation bits. More OTP-faithful than the per-runtime table
  (OTP's atom table is effectively never GC'd).
- **Stable-address entries.** Each entry is `Box::leak`ed to `&'static
  AtomEntry`, so `resolve(index) -> Option<&'static AtomEntry>` hands out a
  reference valid for the process life that never moves as the index vector
  grows (`resolved_reference_stays_valid_across_further_interns`). **This is the
  mechanism that resolves Wall 1** (below).
- Lives in `dreamvm-term` (layer 4), NOT `dreamvm-atom-table` (layer 5, above
  it), so `Term`'s parameterless `Eq`/`Ord`/`Hash`/`Display` trait impls can
  reach it. ADR 0004 clean: it is an index cache over the canonical
  `erly_symbols::Atom`, not a fork.
- Concurrency: single `RwLock` for this cut (correct + simple). A lock-free
  append-only read path is the documented follow-up **iff** the flip's
  measurement shows the per-comparison read regresses the atom-heavy rows --
  correctness first, then measure, then optimise (see Wall 3).

Test evidence: `cargo test -p dreamvm-term --lib atom_registry` -> 8/8 pass;
full `dreamvm-term` lib suite 375/375 pass (unperturbed); fmt + clippy
`-D warnings` clean on the crate.

## Design validation against the actual tree (what the design doc got right)

- The `0b011` atom tag is reserved-unused in `tagged.rs` today; the immediate
  encoding (`(packed_low40() << 3) | TAG_ATOM`) is already specced and
  `AtomIndex::packed_low40()` already exists. Correct.
- `size_of::<Term>() == 8` already holds; the flip does not change term width
  (atoms are already 8 bytes -- boxed, but a word). The wins are on the
  clone/drop/eq/drop-glue axes, not width.
- The clone/drop machinery in `tagged.rs` already routes immediates through the
  `_ => w` (clone) / `_ => {}` (drop) no-op arms. Deleting `Boxed::Atom` and
  making the word immediate means atoms fall into those existing arms for free
  -- `deep_copy_boxed`, `clone_boxed`, and the GC interior walks all lose their
  `Boxed::Atom` arm and treat atoms as inert immediates (a comment at
  `tagged.rs` `deep_copy_boxed` even already asserts "the field-name atoms are
  immediates" aspirationally). This half is genuinely low-risk.

## The three walls (design gaps beyond the doc)

### Wall 1 -- "zero downstream churn" is only true via a mechanism the doc did not specify (RESOLVED)

The step-b design (and the N3-as-built note) claim the projection makes the flip
"invisible to consumers ... with zero downstream churn." That is **false as
literally stated**: `ReprView::Atom(&'a AtomIndex)` (`repr_view.rs:76`) and
`Term::as_atom(&self) -> Option<&AtomIndex>` (`term.rs:1582`) hand out a
*borrow* of a stored `AtomIndex`. An immediate atom has **no stored `AtomIndex`
to borrow**, so a naive flip forces the arm to become by-value
`ReprView::Atom(AtomIndex)` + `as_atom -> Option<AtomIndex>`, rippling across
the **~320 workspace files** that match `ReprView::Atom(a)` (and paying an
`Arc<str>` clone per `view()`).

**Resolution (built): the immortal + stable-address registry.** Because
registry entries are `Box::leak`ed and never move, `Term::view`'s atom arm can
return `ReprView::Atom(&'static AtomIndex)` borrowed from
`atom_registry::resolve(index)` -- a `&'static` coerces to `&'a` for any `'a`.
The ~320 sites keep borrowing a real `&AtomIndex` and never change. This is why
the registry is the *load-bearing* prerequisite, and why it MUST be immortal:
the doc treated the registry as "just a lookup table," but its immortality is
what buys the zero-churn projection. `as_atom` similarly returns
`Some(resolve(index)?.atom_index())` as `&'static`.

Cost note: `view()` of an atom becomes a registry `resolve` (an `RwLock` read +
array index) instead of a boxed-pointer deref. Comparable IF the read is cheap
(see Wall 3).

### Wall 2 -- multi-table canonicalization: index must be canonical at the *Term boundary*, not by rewriting `dreamvm-atom-table` (RESOLVED)

The design says "the per-runtime `AtomTable` becomes a thin facade over the
global (or retires)" -- i.e. rewrite the layer-5 crate + reconcile its ~30
instantiations. That is a large, separate, risky change. The real requirement is
narrower: **every atom that becomes a `Term` must carry a canonical global
index** (else two `AtomTable` instances that assign "foo" different indices
produce two immediate words that compare unequal -- a split-atom silent
divergence).

**Resolution: canonicalize at the three `Term`-construction choke points**, not
in `dreamvm-atom-table`:

- `Term::atom(a)` (`term.rs:702`) -> `atom_registry::intern_atom(&a)` -> pack the
  canonical index into the immediate word.
- `Term::atom_indexed(idx)` (`term.rs:1542`) and `From<AtomIndex> for Term`
  (`term.rs:4740`) -> `atom_registry::intern_atom(idx.atom())`, **ignoring
  `idx`'s per-table packed index** and re-deriving the canonical one. `idx`
  carries the `Arc<str>`, so this is a cheap hash lookup.

`dreamvm-atom-table` is then **untouched**: it keeps its own index space for its
own `by_index`/`by_raw_index` (the 17 external callers -- channel-number / ref /
port string parsing, which are node-name-atom concerns, not term-atom identity).
The moment any atom becomes a `Term`, it is canonical. This collapses Wall 2
from "rewrite a crate + 30 sites" to "3 constructor edits in `term.rs`."

### Wall 3 -- the flatmap atom-key ordering regime is atom-INDEX order, which the design doc mis-states as "name-order" (THE hard one; resolvable, needs validation)

This is a **flat error in the step-b design doc** (section 5.2 / the task brief),
and it is the silent-divergence risk.

The design says atoms must "keep name-order semantics" everywhere, and its
ord0-in-word / registry-string-compare machinery correctly serves **general term
comparison** (`<`, `compare/2`, `ordered_set`, `lists:sort`) -- atoms there
compare lexicographically by name. **But OTP flatmaps are a documented
exception**: the atom partition of a flatmap's keys is ordered by **atom-table
index**, not by name (`utils.c:1999`: "All keys are sorted in term order except
atoms which are sorted by atom index"). DREAM replicates this exactly:
`otp_map_key_cmp` (`term.rs:4664`) and `otp_map_compare_order` (`term.rs:4633`)
sort the atom key partition by `AtomIndex::index()`.

The immediate-atom flip **necessarily reassigns every atom's index** (from the
per-runtime sharded `AtomTable`'s `(shard<<20)|local` to the registry's
monotonic intern order). So the flip changes the *relative index order of
atoms*, which changes:

1. `compare/2` direction for equal-size atom-keyed flatmaps (map-vs-map).
2. Any flatmap **iteration / ETF encode order** that emits keys in stored /
   index order -- **the exact surface task #33 ("ETF map-pair ordering diverges
   from OTP") just fixed.**

The design doc provides no mechanism for this because it wrongly assumed maps
were name-ordered. Neither ord0 nor the registry string-compare helps: this is
an index-*order* observable, and the index assignment itself moves.

**Resolution (needs a decision + validation, NOT a blind flip):**

- Flatmap atom-key order is genuinely VM-internal state and OTP itself does
  **not** guarantee it across systems/versions (two OTP nodes with different
  atom-intern histories emit different flatmap key byte order). So DREAM's
  indices already do not byte-match OTP's; whatever makes task #33 green today
  is NOT "DREAM index order == OTP index order" (that is impossible). The flip
  must (a) determine what task #33's oracle actually asserts, and (b) ensure the
  registry's monotonic order keeps it green.
- **Required validation before the flip lands:** audit the ETF/map differential
  oracle methodology. If it **byte-compares** atom-keyed flatmap encodings
  against OTP, that assertion is already OTP-intern-order-dependent and must be
  a term-decode comparison (order-robust) or restricted to single-atom /
  number-keyed maps; the flip then cannot regress it. If it **term-compares**
  (decode then `==`), the flip is order-safe by construction and only the
  intra-DREAM `compare/2` direction for equal-size atom maps can move -- which
  is itself OTP-unspecified, but any DREAM test pinning a specific direction
  must be re-derived.
- **Decision to make explicit in the flip commit:** whether `otp_map_key_cmp`
  keeps using the (now-registry) index -- which is a valid, deterministic,
  OTP-shaped order -- or is redefined. Recommendation: keep index-order
  (registry index is exactly the "atom table index" OTP's rule names), and pin
  the invariant with a differential test that is order-*robust* (decode-compare),
  explicitly documenting that flatmap atom-key *byte* order is not a cross-VM
  guarantee. This makes the flip's map behavior OTP-faithful in the way that is
  actually specifiable.

This wall is why the flip is not a mechanical projection swap and why it needs
its own careful, oracle-audited commit -- exactly the "should NOT be rushed
inside a single lane" the step-a doc warned about, now with the specific reason.

## The staged commit sequence for the flip (the recipe)

Each step individually green; the flip step (3) is the atomic, Miri-gated,
oracle-audited one.

1. **[LANDED] Global atom registry.** `atom_registry.rs` -- canonical,
   immortal, stable-address. Done, tested, committed.
2. **Canonicalize at the Term boundary (SAFE prep, keeps atoms boxed).** Route
   `Term::atom` / `atom_indexed` / `From<AtomIndex>` through
   `atom_registry::intern_atom`, so every atom `Term` carries a canonical index
   while still boxed. **This step is NOT behavior-neutral** -- it changes
   `AtomIndex::index()` values, hence `otp_map_key_cmp` order (Wall 3). So it is
   the step that must land WITH the map-order oracle audit, not before it. Gate:
   the golden oracle + the ETF/map differential (audited per Wall 3) + full
   `dreamvm-term` + the interp map sweeps. This isolates the index-order change
   from the encoding change, so a regression here is unambiguously "index order
   moved," not "immediate encoding broke."
3. **The immediate flip (atomic, `dreamvm-term` only).** Add `TAG_ATOM` encode/
   decode to `tagged.rs`; rewrite the atom arms of `view` / `view_mut` /
   `into_owned` / `classify` / `Eq` / `Ord` / `Hash` / `Display` to decode the
   word + `resolve` the registry (returning `&'static AtomIndex` for the view
   arms -- Wall 1); delete `Boxed::Atom` from the `Boxed` enum and every match
   arm (`clone_boxed`, `deep_copy_boxed`, `view`, `view_mut`, `into_owned`, the
   GC interior walks -- they lose the arm, atoms become inert immediates).
   `Term::atom` packs `(intern_atom(&a).index() ... ) << 3 | TAG_ATOM`.
   Decision (§Wall 3 note): word = index-only (24 bits) with ord0 fetched from
   the registry in `cmp`, OR pack ord0 (32b) + index (24b) = 56b in the 61
   available for a lookup-free common-case `cmp`. Recommend index-only first
   (simpler, one fewer bit-layout invariant), measure `cmp`, add ord0-in-word
   only if the registry read shows up hot. Gate: golden oracle replay + `cargo
   +nightly miri test -p dreamvm-term` + the full ADR-0008 differential +
   BOTH GC flip states (`safe-cons-box` and `unsafe-arena`) + BOTH JIT configs.
4. **JIT / ETF / GC touch-ups.** JIT `compiler.rs` atom materialization + guards
   move to the immediate rep (the atom cache-key becomes the canonical index --
   different names always differ, a simplification). ETF decode already routes
   through the `Term::atom(...)`/`mk_atom` constructors (absorbed by step 3 if
   they call the canonicalizing constructor). GC: verify no rootset walk expects
   a boxed atom (they fall to the immediate arm).
5. **Re-pins.** `crates/dreamvm-nif/benches/b2b3_conversion.rs` alloc counts drop
   by one alloc per atom conversion (atoms stop boxing) -- re-pin and state the
   delta in the bench's run doc, per its documented contingency.
6. **Measure.** counters_add (the `ok` storm -- expect the ~15.2x residual to
   drop, clone/drop refcount traffic gone), gen_server / ring / pingpong (atom
   machinery), fib / sieve (MUST stay neutral -- the step-a honesty gate proved
   they are not atom-bound; if they move, the model is wrong), etf / jiffy,
   timer compiled marginal. Interleaved A/B `instructions:u` vs a saved
   pre-change binary.

## Go / no-go recommendation

- **Ship the registry (step 1).** Landed, tested, sound, zero behavior change.
  It is the concrete named prerequisite with a definite next consumer; it is not
  speculative infra.
- **Stage steps 2-6 as the flip's own lane**, sequenced with the Wall 3 oracle
  audit as the FIRST action (before any index-order change lands). The flip is a
  genuine multi-commit structural change whose correctness hinges on the flatmap
  ordering surface; it must not be force-landed under budget pressure. The
  registry removed the two mechanical walls (1 and 2); Wall 3 is a validation
  task, not a coding blocker, but it is the one that would silently diverge if
  skipped.

## Deviations from the design doc (call-outs)

- The doc's "zero downstream churn" claim is only true via the immortal
  stable-address registry (Wall 1) -- the doc treated immortality as incidental;
  it is load-bearing.
- The doc's "rewrite `dreamvm-atom-table` into a facade" is unnecessary;
  canonicalize at the three `Term` construction sites instead (Wall 2).
- The doc's "maps keep name-order semantics" is **wrong** for the flatmap atom
  partition (OTP uses atom-index order there); the flip must decide + validate
  the index-order surface, not assume name-order (Wall 3).
