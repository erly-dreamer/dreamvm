//! Frozen golden-vector oracle for `Term` -- narrow-`Term` N3 step 1 (ADR 0013).
//!
//! # What this is
//!
//! A curated corpus of `Term` values, each exercising one `Repr` arm or one
//! documented semantic edge, together with a COMMITTED fixture
//! (`tests/golden/term_golden.txt`) recording the observable projections this
//! crate owns:
//!
//! - `Debug` (`{:?}`),
//! - `Display` (OTP `~p` shape),
//! - a stable fixed-seed `Hash` (FNV-1a 64, reproducible across runs and std
//!   versions -- the std `DefaultHasher` seed is not contractually stable, so
//!   the oracle uses its own hasher),
//! - the pairwise `Ord` matrix over the orderable subset (`<`/`=`/`>`),
//! - the pairwise `Eq` matrix over the orderable subset.
//!
//! # Why it exists
//!
//! This is the frozen oracle the N3 representation flip (step 4: `Term(u64)`
//! tagged word) is replayed against. The corpus and its serialization are
//! built here on the CURRENT (N0 boxed-`Repr`) enum, so the replay test
//! passes today by construction -- proving the corpus + serialization are
//! correct. After the step-4 flip, the same replay re-runs unchanged: any
//! divergence in `Debug`/`Display`/`Hash`/`Ord`/`Eq` for any corpus entry is
//! a hard test failure naming the entry and the projection, catching a silent
//! semantics regression in the storage flip. See
//! `docs/design/narrow-term-n3-playbook.md` section 6.1 and
//! `docs/crates/dreamvm-term.md`.
//!
//! # Scope of the frozen projections (and what is deliberately absent)
//!
//! ETF wire bytes (`term_to_binary`) are listed in the playbook's corpus but
//! are NOT frozen here: ETF lives in `dreamvm-etf`, which DEPENDS ON
//! `dreamvm-term` (foundation tier). A `dreamvm-term` test cannot reach the
//! encoder without inverting the layer DAG. The ETF projection is covered by
//! the ADR-0008 differential `.beam` gate (step 4's merge bar) and may grow a
//! sibling golden fixture on the `dreamvm-etf` side; it is out of this
//! crate's reach by construction. The projections frozen here are exactly the
//! ones `dreamvm-term` owns.
//!
//! `NonValue` and `MatchContext` are internal sentinels: `term_rank` panics
//! on them, so they cannot appear in the pairwise `Ord`/`Eq` matrices. Their
//! `Debug`/`Display`/`Hash` ARE frozen (the per-entry rows). Resources order
//! by `Arc` pointer address (run-nondeterministic), so the corpus carries
//! exactly ONE resource entry -- its rank-vs-other-types ordering is
//! deterministic, and no resource-vs-resource pointer compare ever enters the
//! frozen matrix.
//!
//! # Regenerating the fixture
//!
//! The fixture is intentionally regenerated only by a human after an
//! INTENTIONAL semantic change (it is the oracle -- do not "fix" a failing
//! replay by regenerating). To regenerate:
//!
//! ```text
//! DREAM_REGEN_GOLDEN=1 cargo test -p dreamvm-term --test golden_vectors
//! ```
//!
//! then review the `git diff` of `term_golden.txt` and confirm every change
//! is expected.
//!
//! # N3 i61-boundary regeneration (narrow-Term N3 step 4, ADR 0013)
//!
//! The tagged-word flip (N3) made the immediate small-int range `i61`
//! (`[-2^60, 2^60-1]`); an `i64` outside it now boxes as a `BigInt`. Three
//! corpus values cross that boundary -- `int_i64_max`, `int_i64_min`, and
//! `bigint_just_past_i61` (2^60) -- so their INTERNAL projections shifted:
//! `debug=Int(..)` -> `debug=BigInt(..)` and their fixed-seed `hash=` value
//! changed (the discriminant byte differs). This fixture was regenerated for
//! exactly those lines. The change is **not BEAM-observable**: every
//! `display=` (`~p`) line and the entire `[ord]` / `[eq]` matrix are
//! byte-identical (the value is the same; the small/big tag is invisible to
//! Erlang, and OTP -- whose own small is `i60` -- likewise bignums these).
//! The `Eq`/`Hash` contract holds because each value now has exactly one
//! canonical representation (always `BigInt`). See ADR 0013
//! "`i61` small-int range vs OTP's `i60`" and the N3 playbook section 6.4.

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use num_bigint::BigInt as NumBigInt;
use num_traits::One;

use dreamvm_term::resource::ErasedResource;
use dreamvm_term::{AtomIndex, Pid, Port, Ref, ResourceRef, Term};

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/golden/term_golden.txt");

// ---------------------------------------------------------------------------
// Fixed-seed reproducible hasher (FNV-1a 64-bit).
//
// The std `DefaultHasher` seed is not a stability contract across std
// versions, and the oracle must produce identical bytes before and after the
// N3 flip regardless of toolchain. FNV-1a is a tiny, fully-specified hash;
// freezing its output pins the `Hash` projection deterministically.
// ---------------------------------------------------------------------------

struct Fnv1a(u64);

impl Fnv1a {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    fn new() -> Self {
        Fnv1a(Self::OFFSET)
    }
}

impl Hasher for Fnv1a {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(Self::PRIME);
        }
    }
}

fn stable_hash(t: &Term) -> u64 {
    let mut h = Fnv1a::new();
    t.hash(&mut h);
    h.finish()
}

// ---------------------------------------------------------------------------
// Corpus builders.
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::from(AtomIndex::pack(s.parse().expect("valid atom"), 0, 0))
}

fn atom_indexed(s: &str, index: u32, generation: u16) -> Term {
    Term::from(AtomIndex::pack(
        s.parse().expect("valid atom"),
        index,
        generation,
    ))
}

fn pid(node: &str, id: u32, serial: u32, creation: u32) -> Term {
    Term::from(Pid::new(erly_symbols::Pid::new(
        node.parse().expect("valid node atom"),
        id,
        serial,
        creation,
    )))
}

fn port(node: &str, id: u64, creation: u32) -> Term {
    Term::from(Port::new(erly_symbols::Port::new(
        node.parse().expect("valid node atom"),
        id,
        creation,
    )))
}

fn reference(node: &str, creation: u32, ids: &[u32]) -> Term {
    Term::from(Ref::new(
        erly_symbols::Ref::new(node.parse().expect("valid node atom"), creation, ids)
            .expect("valid ref"),
    ))
}

/// A minimal `ErasedResource` so the corpus can carry exactly one resource
/// term (identity `=:=`, rank-with-refs ordering).
struct GoldenResource;
impl ErasedResource for GoldenResource {
    fn is_closed(&self) -> bool {
        false
    }
    fn force_close(&self) {}
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn resource() -> Term {
    let inner: Arc<dyn ErasedResource> = Arc::new(GoldenResource);
    Term::resource(ResourceRef::from_erased(inner, "golden::Resource"))
}

fn proper_list(elems: &[i64]) -> Term {
    let mut t = Term::nil();
    for &n in elems.iter().rev() {
        t = Term::cons(Term::int(n), t);
    }
    t
}

/// A long cons spine (exercises the iterative Drop/Clone/Hash/Eq paths). Kept
/// at 200k rather than the playbook's 1e6 so the replay test stays fast; the
/// dedicated overflow guards in `term_ordering_property.rs` already pin the
/// million-plus-element stack-safety boundary, so this entry's job is only to
/// put a large spine through the FROZEN projections (Debug truncates, Hash
/// folds the spine), not to re-prove overflow safety.
fn long_list(len: usize) -> Term {
    let mut t = Term::nil();
    for i in (0..len).rev() {
        t = Term::cons(Term::int(i as i64), t);
    }
    t
}

/// A corpus entry: a stable name, the term, and whether its `Hash` is
/// freezable. A resource hashes its `Arc` pointer address (`as_ptr`), which is
/// run-nondeterministic, so its `hash=` line is recorded as a sentinel rather
/// than a concrete value -- its Debug/Display and its (deterministic, single-
/// resource) ordering rows are still frozen.
struct Entry {
    name: &'static str,
    term: Term,
    /// `false` only for terms whose `Hash` is identity/pointer-based.
    frozen_hash: bool,
}

fn e(name: &'static str, term: Term) -> Entry {
    Entry {
        name,
        term,
        frozen_hash: true,
    }
}

/// An entry whose `Hash` is pointer/identity-based and therefore not frozen.
fn e_unhashed(name: &'static str, term: Term) -> Entry {
    Entry {
        name,
        term,
        frozen_hash: false,
    }
}

/// The full curated corpus. The name is the fixture key and the failure
/// label; it MUST be stable across edits (the fixture is keyed by name, not
/// position, so reordering is harmless).
fn corpus() -> Vec<Entry> {
    let i61_max: i64 = (1i64 << 60) - 1;
    let i61_min: i64 = -(1i64 << 60);
    // 2^60 -- one past the i61 small range; OTP keeps it small (i60..i64), DREAM
    // bignums it at the i61 edge. The VALUE is identical, so the observable is
    // identical -- the mandated "i61 vs i60" case.
    let just_past_i61: NumBigInt = NumBigInt::one() << 60u32;
    let i64_max_plus_one: NumBigInt = (NumBigInt::one() << 63u32) + NumBigInt::one();

    vec![
        // --- number rank: small ints across the i61 boundary ---
        e("int_zero", Term::int(0)),
        e("int_pos", Term::int(42)),
        e("int_neg", Term::int(-42)),
        e("int_i61_max", Term::int(i61_max)),
        e("int_i61_min", Term::int(i61_min)),
        e("int_i64_max", Term::int(i64::MAX)),
        e("int_i64_min", Term::int(i64::MIN)),
        // --- bignums just inside/outside i64 and at the i61 edge ---
        e("bigint_just_past_i61", Term::bigint(just_past_i61)),
        e("bigint_past_i64", Term::bigint(i64_max_plus_one)),
        e("bigint_huge", Term::bigint(NumBigInt::one() << 200u32)),
        e(
            "bigint_huge_neg",
            Term::bigint(-(NumBigInt::one() << 200u32)),
        ),
        // --- floats incl. -0.0, NaN bit patterns, subnormals ---
        e("float_zero", Term::float(0.0)),
        e("float_neg_zero", Term::float(-0.0)),
        e("float_pi", Term::float(std::f64::consts::PI)),
        e(
            "float_nan",
            Term::float(f64::from_bits(0x7ff8_0000_0000_0001)),
        ),
        e("float_subnormal", Term::float(f64::from_bits(1))),
        e("float_inf", Term::float(f64::INFINITY)),
        // --- atoms: tabled, untabled-gen, lexicographic pairs, quoting ---
        e("atom_a", atom("a")),
        e("atom_b", atom("b")),
        e(
            "atom_untabled",
            Term::atom("untabled".parse().expect("valid atom")),
        ),
        e("atom_indexed", atom_indexed("indexed", 7, 3)),
        e("atom_needs_quote", atom("Hello World")),
        e("atom_empty", atom("")),
        // --- ref (1..5 id-words, trailing-zero-stripping case) ---
        e("ref_one_id", reference("nonode@nohost", 0, &[1])),
        e(
            "ref_three_ids",
            reference("nonode@nohost", 0, &[10, 20, 30]),
        ),
        e("ref_trailing_zero", reference("nonode@nohost", 0, &[5, 0])),
        // --- port (immediate-packable + remote) ---
        e("port_local", port("nonode@nohost", 1234, 0)),
        e("port_remote", port("other@host", 99, 5)),
        // --- resource (exactly one -- pointer-order/hash nondeterminism;
        //     hash NOT frozen, ordering rows are deterministic with one entry) ---
        e_unhashed("resource_single", resource()),
        // --- pid: immediate-packable AND the same-identity twin shape ---
        e("pid_local", pid("nonode@nohost", 7, 2, 0)),
        e("pid_remote", pid("other@host", 7, 2, 9)),
        // --- tuple (empty, small, nested) ---
        e("tuple_empty", Term::tuple(vec![])),
        e("tuple_small", Term::tuple(vec![atom("ok"), Term::int(1)])),
        e(
            "tuple_nested",
            Term::tuple(vec![Term::tuple(vec![Term::int(1)]), Term::nil()]),
        ),
        // --- maps: flat at the 32-entry boundary, HAMT past it, flat-vs-HAMT ---
        e("map_empty", Term::map_from_pairs(vec![])),
        e(
            "map_small",
            Term::map_from_pairs(vec![(atom("b"), Term::int(2)), (atom("a"), Term::int(1))]),
        ),
        e(
            "map_flat_32",
            Term::map_from_pairs((0..32).map(|i| (Term::int(i), Term::int(i * 10))).collect()),
        ),
        e(
            "map_hamt_33",
            Term::map_from_pairs((0..33).map(|i| (Term::int(i), Term::int(i * 10))).collect()),
        ),
        // --- nil + lists (proper, improper, printable-string, long spine) ---
        e("nil", Term::nil()),
        e("list_proper", proper_list(&[1, 2, 3])),
        e(
            "list_improper",
            Term::cons(Term::int(1), Term::cons(Term::int(2), Term::int(3))),
        ),
        e("list_string", proper_list(&[104, 105])), // "hi"
        e("list_long_spine", long_list(200_000)),
        // --- binaries + sub-byte bitstrings + the demote invariant ---
        e("binary_empty", Term::binary(vec![])),
        e("binary_bytes", Term::binary(vec![1, 2, 255])),
        e(
            "bitstring_sub_byte",
            Term::bitstring(Arc::from(vec![0b1010_0000u8].as_slice()), 0, 3),
        ),
        e(
            "bitstring_byte_aligned_demotes",
            // byte-aligned view => demotes to Repr::Binary (canonical-repr invariant)
            Term::bitstring(Arc::from(vec![0xAB, 0xCD].as_slice()), 0, 16),
        ),
        // --- internal sentinel (Debug/Display/Hash only; not in cmp matrix) ---
        e("non_value", Term::NON_VALUE),
    ]
}

/// The subset of the corpus that is orderable (excludes the internal
/// sentinels `term_rank` panics on). Used for the pairwise `Ord`/`Eq`
/// matrices.
fn orderable(entries: &[Entry]) -> Vec<&Entry> {
    entries
        .iter()
        .filter(|entry| entry.name != "non_value")
        .collect()
}

// ---------------------------------------------------------------------------
// Serialization.
// ---------------------------------------------------------------------------

fn ord_char(o: std::cmp::Ordering) -> char {
    match o {
        std::cmp::Ordering::Less => '<',
        std::cmp::Ordering::Equal => '=',
        std::cmp::Ordering::Greater => '>',
    }
}

/// Render the entire corpus to the canonical fixture string. The format is
/// line-oriented ASCII, human-reviewable in `git diff`:
///
/// ```text
/// # comment lines start with '#'
/// [entry NAME]
/// debug=<one-line Debug>
/// display=<one-line Display>
/// hash=<hex fixed-seed FNV-1a 64>
/// [ord]
/// NAME_A NAME_B <|=|>      (only A<=B pairs, over the orderable subset)
/// [eq]
/// NAME_A NAME_B 0|1        (only A<=B pairs, over the orderable subset)
/// ```
fn render(entries: &[Entry]) -> String {
    let mut out = String::new();
    out.push_str("# Frozen golden-vector oracle for dreamvm-term Term.\n");
    out.push_str("# Generated by tests/golden_vectors.rs (narrow-Term N3 step 1, ADR 0013).\n");
    out.push_str("# Regenerate ONLY after an intentional semantic change:\n");
    out.push_str("#   DREAM_REGEN_GOLDEN=1 cargo test -p dreamvm-term --test golden_vectors\n");
    out.push_str("# then review the diff. This is the oracle; do not edit by hand.\n");

    // Per-entry projections. Debug is collapsed to a single line (long-spine
    // entries would otherwise span many lines and defeat line-diff review);
    // the collapse is lossless for the comparison because the replay collapses
    // identically. A pointer/identity-hashed entry records a sentinel for its
    // hash (its concrete value is run-nondeterministic by design).
    for entry in entries {
        out.push_str(&format!("[entry {}]\n", entry.name));
        out.push_str(&format!(
            "debug={}\n",
            one_line(&format!("{:?}", entry.term))
        ));
        out.push_str(&format!(
            "display={}\n",
            one_line(&format!("{}", entry.term))
        ));
        if entry.frozen_hash {
            out.push_str(&format!("hash={:016x}\n", stable_hash(&entry.term)));
        } else {
            out.push_str("hash=<identity-hashed:not-frozen>\n");
        }
    }

    let ord = orderable(entries);

    out.push_str("[ord]\n");
    for (i, a) in ord.iter().enumerate() {
        for b in ord.iter().skip(i) {
            out.push_str(&format!(
                "{} {} {}\n",
                a.name,
                b.name,
                ord_char(a.term.cmp(&b.term))
            ));
        }
    }

    out.push_str("[eq]\n");
    for (i, a) in ord.iter().enumerate() {
        for b in ord.iter().skip(i) {
            out.push_str(&format!(
                "{} {} {}\n",
                a.name,
                b.name,
                u8::from(a.term == b.term)
            ));
        }
    }

    out
}

/// Collapse a multi-line render to a single line (newlines -> `\n` literal,
/// truncated to keep the long-spine Debug from bloating the fixture). The
/// truncation is deterministic, so before/after compare identically.
fn one_line(s: &str) -> String {
    let escaped = s.replace('\n', "\\n");
    if escaped.len() > 4096 {
        format!("{}...<len={}>", &escaped[..4096], escaped.len())
    } else {
        escaped
    }
}

// ---------------------------------------------------------------------------
// The freeze/replay test.
// ---------------------------------------------------------------------------

#[test]
fn golden_vectors_match_frozen_oracle() {
    let entries = corpus();
    let rendered = render(&entries);

    if std::env::var_os("DREAM_REGEN_GOLDEN").is_some() {
        std::fs::write(FIXTURE, &rendered).expect("write golden fixture");
        eprintln!("regenerated {FIXTURE}");
        return;
    }

    let frozen = std::fs::read_to_string(FIXTURE).unwrap_or_else(|e| {
        panic!(
            "golden fixture {FIXTURE} missing ({e}); regenerate with \
             DREAM_REGEN_GOLDEN=1 cargo test -p dreamvm-term --test golden_vectors"
        )
    });

    if frozen == rendered {
        return;
    }

    // Produce a precise, line-level diff naming the first divergence so a
    // step-4 regression points straight at the offending entry + projection.
    let mut frozen_lines = frozen.lines();
    let mut rendered_lines = rendered.lines();
    let mut lineno = 0;
    loop {
        lineno += 1;
        match (frozen_lines.next(), rendered_lines.next()) {
            (Some(f), Some(r)) if f == r => continue,
            (f, r) => {
                panic!(
                    "golden-vector divergence at line {lineno}:\n  frozen:   {:?}\n  current:  {:?}\n\
                     A projection (Debug/Display/Hash/Ord/Eq) changed for some corpus entry. \
                     If this is an INTENTIONAL semantic change, regenerate with \
                     DREAM_REGEN_GOLDEN=1 and review the diff; otherwise it is a regression \
                     (e.g. an N3 storage-flip bug).",
                    f, r
                );
            }
        }
    }
}
