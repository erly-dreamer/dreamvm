//! Reference representation faithfulness under `copy_into` (serving-flip HOP 10).
//!
//! # What this pins
//!
//! The serving core-scale flip has been blocked for nine hops by a ~1/36k
//! gen_server:call reply orphan under `+S N` work-stealing. Every hop proved the
//! delivery / routing / scan / wakeup machinery robust; NONE tested whether the
//! delivered `[alias|Ref]` reply tag still term-EQUALS (`=:=`) the parked
//! `receive` pattern's `Ref` after the reference travelled through the live copy
//! path. The gen:call reference is copied on every cross-process hop (request in,
//! reply out) via `Term::copy_into` -- a deep clone of the boxed reference. If any
//! copy re-stamped the creation, re-packed the id-word array, or produced a
//! normalised-vs-expanded representation, the `=:=` match would fail and the
//! reply would be orphaned.
//!
//! This is the term-level executable proof that a boxed reference -- bare, and
//! inside the exact `{[alias|Ref], ok}` reply shape -- survives repeated
//! `copy_into` with `=:=` (and full `Ord`) identity intact, matching OTP's
//! representation-independent reference equality.

use dreamvm_term::{Arena, Ref, Term, next_ref_counter, ref_counter_words};
use std::cmp::Ordering;

/// Mint a fresh node-local reference exactly as production does
/// (`erlang:make_ref/0` / `monitor` alias / timer refs all share this shape:
/// node `nonode@nohost`, creation 0, 3-word id `[lo, hi, 0]` drawn from the
/// node-wide counter -- see `dreamvm-bif-erlang::magic_ref::mint_magic_ref` and
/// `identity.rs`).
fn mint_local_ref() -> Ref {
    let counter = next_ref_counter();
    let (lo, hi) = ref_counter_words(counter);
    let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid node atom");
    let inner = erly_symbols::Ref::new(node, 0, &[lo, hi, 0]).expect("valid 3-word ref");
    Ref::new(inner)
}

/// The `[alias|Ref]` reply-tag cons wrapped in the `{Tag, Reply}` gen:call reply
/// tuple -- the exact term shape the serving orphan carried.
fn alias_reply(r: &Ref) -> Term {
    let alias_atom = Term::atom(erly_symbols::Atom::from_utf8(b"alias").expect("valid atom"));
    let tag = Term::cons(alias_atom, Term::reference(r.clone()));
    let reply = Term::atom(erly_symbols::Atom::from_utf8(b"ok").expect("valid atom"));
    Term::tuple(vec![tag, reply])
}

/// A bare boxed reference survives a single `copy_into(off_heap)` with `=:=`
/// (and `Ord::Equal`) intact -- no re-stamp, no re-pack.
#[test]
fn bare_ref_survives_copy_into_off_heap() {
    let r = mint_local_ref();
    let original = Term::reference(r.clone());
    let copied = original.copy_into(&mut Arena::off_heap());

    assert_eq!(copied, original, "copied reference must `=:=` the original");
    assert_eq!(
        copied.cmp(&original),
        Ordering::Equal,
        "copied reference must sort Equal to the original (Ord/Eq consistency)"
    );
    assert_eq!(
        copied.as_reference(),
        Some(&r),
        "the copied reference's inner value must equal the minted `Ref`"
    );
}

/// The `{[alias|Ref], ok}` reply tuple survives a chain of `copy_into` hops
/// (request in, reply out, and any migration-driven re-detach) with `=:=`
/// intact, and the delivered tag's tail reference still `=:=` the original
/// minted `Ref` -- the exact comparison the caller's `receive {[alias|Ref], R}`
/// performs.
#[test]
fn alias_reply_tag_ref_survives_repeated_copy_into() {
    let mref = mint_local_ref();
    let original = alias_reply(&mref);

    // Simulate the multi-hop live path: the reference is deep-copied on every
    // cross-process send. Ten hops is far more than the two a gen:call pays;
    // any per-copy drift would compound and show here.
    let mut delivered = original.clone();
    for hop in 0..10 {
        delivered = delivered.copy_into(&mut Arena::off_heap());
        assert_eq!(
            delivered, original,
            "the reply tuple diverged from the original at copy hop {hop}"
        );
    }

    // Extract the delivered tag's tail reference and compare it to the pattern's
    // bound `Ref` -- the `=:=` the selective receive runs on the reply tag.
    let elems = delivered.as_tuple().expect("delivered reply is a 2-tuple");
    let (head, tail) = elems[0]
        .as_cons()
        .expect("reply tag is a cons `[alias|Ref]`");
    assert_eq!(
        *head,
        Term::atom(erly_symbols::Atom::from_utf8(b"alias").expect("valid atom")),
        "the reply tag head must be the atom `alias`"
    );
    let pattern_tag = {
        // The pattern the caller holds is itself a copy of the same minted Ref.
        let alias_atom = Term::atom(erly_symbols::Atom::from_utf8(b"alias").expect("valid atom"));
        Term::cons(alias_atom, Term::reference(mref.clone()))
    };
    assert_eq!(
        *tail,
        Term::reference(mref.clone()),
        "the delivered tag's tail reference must `=:=` the parked pattern's `Ref`"
    );
    assert_eq!(
        elems[0], pattern_tag,
        "the whole `[alias|Ref]` delivered tag must `=:=` the parked pattern tag"
    );
}

/// Negative control (teeth): two distinct minted references never `=:=`. If the
/// copy tests above passed only because the reference comparison was degenerate
/// (e.g. always-equal), this would also pass falsely -- it must not.
#[test]
fn distinct_refs_are_not_equal() {
    let a = Term::reference(mint_local_ref());
    let b = Term::reference(mint_local_ref());
    assert_ne!(a, b, "two independently minted references must not `=:=`");
    assert_ne!(
        a.cmp(&b),
        Ordering::Equal,
        "two distinct references must not sort Equal"
    );
}

/// Reference `=:=` DISTINGUISHES `creation`, matching OTP's `utils.c`
/// `CMP_NODES`. `CMP_NODES` compares node `ErlNode*` *entries* keyed by
/// `(sysname, creation)`: two refs naming the same node NAME but from different
/// incarnations point to different entries and compare NOT equal, ordered by
/// creation (verified live against OTP 29.0.1). The copy path stays robust not
/// because comparison ignores creation, but because `copy_into` is a FAITHFUL
/// clone (creation preserved, never re-stamped) and every reachable this-node
/// ref carries creation 0 (mint + dist collect-boundary internalization) -- so
/// the reply tag and the parked pattern always share the same creation. A copy
/// that DID re-stamp creation would now break the match, which is exactly why
/// the faithful-clone guarantee (proved by the tests above) matters.
#[test]
fn same_node_refs_with_different_creation_are_distinct() {
    let node = erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("valid node atom");
    let ids = [7u32, 3, 0];
    let creation_zero = Term::reference(Ref::new(
        erly_symbols::Ref::new(node.clone(), 0, &ids).expect("valid ref"),
    ));
    let creation_seven = Term::reference(Ref::new(
        erly_symbols::Ref::new(node, 7, &ids).expect("valid ref"),
    ));

    assert_ne!(
        creation_zero, creation_seven,
        "two same-name references from different incarnations (different \
         creation) must NOT `=:=` (OTP CMP_NODES compares creation)"
    );
    assert_eq!(
        creation_zero.cmp(&creation_seven),
        Ordering::Less,
        "creation enters reference ordering: lower creation sorts first"
    );
}
