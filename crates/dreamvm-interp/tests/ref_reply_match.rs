//! Reference reply-tag term-equality under the live cross-process copy path
//! (serving-flip HOP 10).
//!
//! # The candidate this guards
//!
//! The serving core-scale flip (`serving_steal_enabled()`) has been blocked for
//! nine hops by a ~1/36k `{timeout,{gen_server,call,...}}` orphan under `+S N`
//! work-stealing. Hops 1-9 proved -- with deterministic strand tests, loom
//! scenarios G/H, a 320k-migration real-thread fault-injection rig, and a real
//! `.beam` nested-receive fixture -- that the orphaned reply is DELIVERED,
//! correctly ROUTED to the right owner, SCANNABLE at the save pointer, and that
//! the migration WAKEUP fires. Every one of those slices modelled or asserted
//! the delivery/routing/scan/wakeup machinery.
//!
//! NONE of them tested the one remaining, logically-primary link: does the
//! delivered `[alias|Ref]` reply tag actually term-EQUAL (`=:=`) the parked
//! `receive` pattern's `Ref` after that reference has travelled through the live
//! copy path? Loom scenario G modelled a generic "staged message" and ASSUMED
//! the pattern match; the real-thread rig used a synthetic receiver, not a real
//! `receive`-clause ref match. If the reference's internal representation
//! diverged across ANY copy -- a re-stamped creation, a re-packed id array, a
//! normalised-vs-expanded repr -- the `=:=` in the caller's `receive` would fail
//! and the reply would be orphaned to the `after` clause: the EXACT symptom
//! (delivered + scannable + woken, but not consumed = not matched).
//!
//! # The gen:call reply-tag round trip, reproduced
//!
//! A `gen_server:call` reference makes a round trip between process heaps: the
//! caller mints it, sends it in the request (one cross-process `copy_into` deep
//! clone into the server's mailbox), and the server replies with the same
//! reference in the reply tag (a second `copy_into` back into the caller's
//! mailbox). `crates/dreamvm-test-fixtures/sources/ref_reply_match.erl` drives
//! that exact round trip through the real interp Dispatcher (`run_scheduled`,
//! live mailboxes + cross-process message copy):
//!
//! - `probe_plain/0`: the reply tag is a bare `Ref`. The caller's selective
//!   `receive {Ref, R}` matches on the bound `Ref` via `=:=` against the
//!   twice-copied delivered reference.
//! - `probe_alias_tag/0`: the reply tag is the EXACT live shape `[alias|Ref]`
//!   (a cons of the atom `alias` and the reference). The caller's
//!   `receive {[alias|Ref], R}` compares the delivered cons's tail reference
//!   against the bound `Ref` via `=:=`.
//!
//! # Why this is representation-independent in DREAM (matching OTP)
//!
//! A reference is a value type (`erly_symbols::Ref`: node + creation + id
//! words); its `copy_into` deep clone (`tagged::deep_copy_word ->
//! Boxed::Ref(r.clone())`) is a faithful value clone -- no re-mint, no
//! re-encode. `=:=` on references routes through `Term::cmp -> compare_refs`,
//! which compares node sysname, then creation, then id words (matching OTP
//! `utils.c` `CMP_NODES`). Local refs are all creation 0 (mint +
//! collect-boundary internalization), so the creation tier is a no-op among
//! them and even a hypothetical re-stamped creation could not break the match
//! here. This test is the executable proof of that end to end.
//!
//! # OTP 29.0.1 oracle (verified live, `erlc` + `mise exec -- erl`)
//!
//!   ref_reply_match:probe_plain/0     -> ok
//!   ref_reply_match:probe_alias_tag/0 -> done
//!
//! A reference-representation divergence under copy would leave the caller's
//! `receive` scanning past the reply: the fixture's `after 2000 -> orphaned`
//! clause fires and the probe returns `orphaned` (the RED symptom).

use dreamvm_term::Term;
use dreamvm_test_harness::Harness;

const FIXTURE: &str = "ref_reply_match";

fn run(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("ref_reply_match fixture must load");
    harness
        .run_scheduled(FIXTURE, function, &[])
        .result
        .unwrap_or_else(|e| panic!("{function}() raised: {e}"))
}

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

/// A bare-reference reply tag that made the full request/reply cross-process
/// round trip term-EQUALS the caller's parked `receive` pattern reference: the
/// reply is consumed (`ok`), not orphaned to the `after` clause.
#[test]
fn bare_ref_reply_tag_matches_the_parked_receive_pattern_after_copy() {
    assert_eq!(
        run("probe_plain"),
        atom("ok"),
        "the twice-copied reply reference must `=:=` the parked pattern reference \
         (got `orphaned` => the reference representation diverged under copy)"
    );
}

/// The EXACT live gen:call reply-tag shape `[alias|Ref]` matches the caller's
/// `receive {[alias|Ref], R}` pattern after the reference made the round trip:
/// the reply is consumed (`done`), not orphaned. This is the term shape the nine
/// prior hops assumed matched but never exercised through a real ref pattern.
#[test]
fn alias_tagged_reply_matches_the_parked_receive_pattern_after_copy() {
    assert_eq!(
        run("probe_alias_tag"),
        atom("done"),
        "the `[alias|Ref]` reply tag's reference must `=:=` the parked pattern's \
         reference (got `orphaned` => the alias-tag reference diverged under copy)"
    );
}

/// Negative control (teeth): a reply tagged with one reference, received on a
/// pattern bound to a DIFFERENT reference, must NOT match -- the `after` clause
/// fires and the probe returns `orphaned`. This proves the two probes above are
/// not vacuous: the `receive` genuinely gates on `=:=` reference identity, so a
/// GREEN there means the twice-copied reference truly term-equalled the
/// original, not that the pattern matched on tuple shape regardless of the ref.
#[test]
fn distinct_references_do_not_match_proving_the_receive_gates_on_ref_identity() {
    assert_eq!(
        run("probe_mismatch"),
        atom("orphaned"),
        "two distinct references must never `=:=`; if this receive matched, the \
         real probes' GREEN would be vacuous (matching on shape, not ref identity)"
    );
}
