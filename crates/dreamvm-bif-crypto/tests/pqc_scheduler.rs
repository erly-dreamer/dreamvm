//! Scheduler-class coverage for the post-quantum crypto surface.
//!
//! OTP 29.0.5 registers ML-KEM key generation, encapsulation, and
//! decapsulation through ordinary NIF entries. ML-DSA key generation,
//! signing, and verification are ordinary too: only SLH-DSA signing selects
//! OTP's separate dirty-CPU signing entry. These tests pin DREAM to that split
//! while also proving the operations remain correct.

use std::sync::Arc;

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_resources::{async_bif, blocking_pool};
use dreamvm_term::{Pid, ReprOwned, Term};
use erly_symbols::Atom;

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("static test atom"))
}

fn test_pid() -> Pid {
    let node = Atom::from_utf8(b"nonode@nohost").expect("static node atom");
    Pid::external(erly_symbols::Pid::new(node, 1, 0, 0))
}

struct SchedulerAttribution {
    accounting: Arc<blocking_pool::BlockingPoolAccounting>,
}

impl SchedulerAttribution {
    fn install() -> Self {
        let accounting = Arc::new(blocking_pool::BlockingPoolAccounting::with_known_pool_size(
            1,
        ));
        blocking_pool::set_current(Arc::clone(&accounting));
        async_bif::set_current_pid(test_pid());
        Self { accounting }
    }

    fn assert_unused(&self) {
        assert_eq!(
            self.accounting.in_flight(),
            0,
            "OTP-direct post-quantum operations must not enter DREAM's blocking pool"
        );
    }
}

impl Drop for SchedulerAttribution {
    fn drop(&mut self) {
        async_bif::clear_current_pid();
        blocking_pool::clear_current();
    }
}

fn dispatch_return(table: &BifTable, function: &str, args: &[Term]) -> Term {
    let bif = table
        .lookup("crypto", function, args.len() as u32)
        .unwrap_or_else(|| panic!("crypto:{function}/{} registered", args.len()));
    match table.dispatch(bif, args).expect("valid post-quantum call") {
        NativeOutcome::Return(term) => term,
        other => panic!(
            "OTP keeps crypto:{function}/{} on an ordinary scheduler, got {other:?}",
            args.len()
        ),
    }
}

fn dispatch_badarg(table: &BifTable, function: &str, args: &[Term]) {
    let bif = table
        .lookup("crypto", function, args.len() as u32)
        .unwrap_or_else(|| panic!("crypto:{function}/{} registered", args.len()));
    let error = table
        .dispatch(bif, args)
        .expect_err("malformed post-quantum input must fail before native work");
    assert!(
        matches!(
            error.value.into_repr_owned(),
            ReprOwned::Atom(value) if value.atom().as_str() == "badarg"
        ),
        "malformed post-quantum input must raise badarg"
    );
}

fn tuple2(term: Term) -> (Term, Term) {
    match term.into_repr_owned() {
        ReprOwned::Tuple(mut elements) if elements.len() == 2 => {
            let second = elements.pop().expect("second tuple element");
            let first = elements.pop().expect("first tuple element");
            (first, second)
        }
        other => panic!("expected two-tuple, got {other:?}"),
    }
}

fn is_true(term: &Term) -> bool {
    matches!(
        term.clone().into_repr_owned(),
        ReprOwned::Atom(value) if value.atom().as_str() == "true"
    )
}

#[test]
fn mlkem_operations_are_direct_and_correct_under_scheduler_attribution() {
    let attribution = SchedulerAttribution::install();
    let table = BifTable::new();

    let (public, private) = tuple2(dispatch_return(
        &table,
        "generate_key",
        &[atom("mlkem512"), Term::nil()],
    ));
    attribution.assert_unused();

    let (secret, ciphertext) = tuple2(dispatch_return(
        &table,
        "encapsulate_key",
        &[atom("mlkem512"), public],
    ));
    attribution.assert_unused();

    let recovered = dispatch_return(
        &table,
        "decapsulate_key",
        &[atom("mlkem512"), private, ciphertext],
    );
    assert_eq!(recovered, secret, "ML-KEM shared secret round trip");
    attribution.assert_unused();

    // The /3 wrapper reaches the same ordinary EVP key-generation entry in
    // OTP. Exercise it separately so neither public arity can silently become
    // a trap.
    let _ = dispatch_return(
        &table,
        "generate_key",
        &[atom("mlkem768"), Term::nil(), atom("undefined")],
    );
    attribution.assert_unused();

    // Length and binary-shape checks are cheap validation and must fail before
    // any lattice primitive or worker admission.
    dispatch_badarg(
        &table,
        "encapsulate_key",
        &[atom("mlkem512"), Term::binary(vec![0; 8])],
    );
    attribution.assert_unused();
}

#[test]
fn mldsa_operations_are_direct_and_correct_under_scheduler_attribution() {
    let attribution = SchedulerAttribution::install();
    let table = BifTable::new();
    let message = Term::binary(b"ordinary scheduler ML-DSA".to_vec());

    let (public, private) = tuple2(dispatch_return(
        &table,
        "generate_key",
        &[atom("mldsa44"), Term::nil()],
    ));
    attribution.assert_unused();

    let signature = dispatch_return(
        &table,
        "sign",
        &[
            atom("mldsa44"),
            atom("none"),
            message.clone(),
            private.clone(),
        ],
    );
    attribution.assert_unused();
    let verified = dispatch_return(
        &table,
        "verify",
        &[
            atom("mldsa44"),
            atom("none"),
            message.clone(),
            signature,
            public.clone(),
        ],
    );
    assert!(is_true(&verified), "ML-DSA sign/verify round trip");
    attribution.assert_unused();

    // The option-bearing wrappers accept only [] for ML-DSA and then reach the
    // same ordinary sign/verify primitive.
    let signature = dispatch_return(
        &table,
        "sign",
        &[
            atom("mldsa44"),
            atom("none"),
            message.clone(),
            private,
            Term::nil(),
        ],
    );
    attribution.assert_unused();
    let verified = dispatch_return(
        &table,
        "verify",
        &[
            atom("mldsa44"),
            atom("none"),
            message,
            signature,
            public,
            Term::nil(),
        ],
    );
    assert!(is_true(&verified), "ML-DSA option-bearing round trip");
    attribution.assert_unused();

    let _ = dispatch_return(
        &table,
        "generate_key",
        &[atom("mldsa65"), Term::nil(), atom("undefined")],
    );
    attribution.assert_unused();

    dispatch_badarg(
        &table,
        "sign",
        &[
            atom("mldsa44"),
            atom("none"),
            Term::binary(b"message".to_vec()),
            Term::binary(vec![0; 8]),
        ],
    );
    attribution.assert_unused();
}
