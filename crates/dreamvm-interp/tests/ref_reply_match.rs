//! Reference reply-tag equality through the real cross-process copy path.
//!
//! # The gen:call reply-tag round trip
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
//! # OTP 29.0.5 oracle (verified live, `erlc` + `mise exec -- erl`)
//!
//!   ref_reply_match:probe_plain/0     -> ok
//!   ref_reply_match:probe_alias_tag/0 -> done
//!
//! A reference-representation divergence under copy leaves the caller's
//! `receive` scanning past the reply: the fixture's `after 2000 -> orphaned`
//! clause fires and the probe returns `orphaned`.

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

const FIXTURE: &str = "ref_reply_match";

fn run(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("ref_reply_match fixture must load");
    harness
        .run_scheduled_etf(FIXTURE, function, &[])
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{function}() raised: {e}"))
}

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom"))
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
/// the reply is consumed (`done`), not orphaned.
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
