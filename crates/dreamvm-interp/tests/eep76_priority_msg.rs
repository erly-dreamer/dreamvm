//! EEP-76 priority messages (OTP 28+): differential parity vs OTP 29.0.5.
//!
//! A message sent with `erlang:send(Alias, Msg, [priority])` to an active
//! *priority alias* (`erlang:alias([priority])`) is placed AHEAD of ordinary
//! messages in the receiver's mailbox -- FIFO within the priority class and
//! FIFO within the ordinary class. Both the priority alias AND the `[priority]`
//! send option are required; missing either yields an ordinary message.
//!
//! Each fixture function returns the mailbox drain order as a list of atoms, so
//! DREAM's result is byte-compared against the OTP 29.0.5 oracle (captured live
//! with `erlc` + `erl -noshell` against the mise-pinned OTP):
//!
//!   inner_before_priority/0 -> [n1,p]  (existing inner precedes later outer)
//!   unalias_before_receive/0 -> []     (inactive alias drops at target fold)
//!   interleave/0  -> [p1,p2,p3,n1,n2,n3]   (priority prefix, then ordinary)
//!   plain_alias/0 -> [n1,p1,n2,p2]         (ordinary alias: no reorder)
//!   no_option/0   -> [n1,p1,n2,p2]         (priority alias, `!` send: no reorder)
//!   across/0      -> [p1,p2,p3,n1,n2,n3]   (cross-process, receiver owns alias)

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm_test_harness::Harness;
use erly_etf::Term;

const FIXTURE: &str = "eep76_priority_msg_test";

fn run(function: &str) -> Term {
    let mut harness = Harness::new();
    harness
        .load_fixture(FIXTURE)
        .expect("eep76_priority_msg_test fixture must load");
    harness
        .run_scheduled_etf(FIXTURE, function, &[])
        .result
        .map(portable)
        .unwrap_or_else(|e| panic!("{function}() raised: {e}"))
}

fn atom(name: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap())
}

/// Build an Erlang proper list of atoms from a slice of names.
fn atom_list(names: &[&str]) -> Term {
    let mut list = Term::Nil;
    for name in names.iter().rev() {
        list = cons(atom(name), list);
    }
    list
}

#[test]
fn priority_messages_precede_ordinary_fifo_within_class() {
    assert_eq!(
        run("interleave"),
        atom_list(&["p1", "p2", "p3", "n1", "n2", "n3"]),
        "priority-alias sends with [priority] must be delivered ahead of ordinary \
         messages, FIFO within each class (OTP 29.0.5: [p1,p2,p3,n1,n2,n3])"
    );
}

#[test]
fn unalias_before_receive_drops_unfolded_priority_signal() {
    assert_eq!(
        run("unalias_before_receive"),
        atom_list(&[]),
        "self send must retain target-fold alias liveness; OTP drops the signal \
         when unalias precedes the first receive"
    );
}

#[test]
fn existing_inner_messages_precede_later_outer_priority() {
    assert_eq!(
        run("inner_before_priority"),
        atom_list(&["n1", "p"]),
        "self process_info makes n1 inner before the later priority signal; \
         OTP preserves its inner receive fast path"
    );
}

#[test]
fn ordinary_alias_ignores_priority_option() {
    assert_eq!(
        run("plain_alias"),
        atom_list(&["n1", "p1", "n2", "p2"]),
        "the [priority] option is honoured only for an active PRIORITY alias; on an \
         ordinary alias the message is ordinary (OTP 29.0.5: [n1,p1,n2,p2])"
    );
}

#[test]
fn priority_alias_without_option_is_ordinary() {
    assert_eq!(
        run("no_option"),
        atom_list(&["n1", "p1", "n2", "p2"]),
        "a send to a priority alias WITHOUT the [priority] option (the `!` operator) \
         is an ordinary message (OTP 29.0.5: [n1,p1,n2,p2])"
    );
}

#[test]
fn cross_process_priority_delivery_matches_otp() {
    assert_eq!(
        run("across"),
        atom_list(&["p1", "p2", "p3", "n1", "n2", "n3"]),
        "a sender delivering to another process's priority alias, while that \
         receiver is parked in a selective receive, still lands the priority \
         messages ahead of the ordinary ones (OTP 29.0.5: [p1,p2,p3,n1,n2,n3])"
    );
}
