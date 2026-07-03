//! `crypto:hash_equals/2` differential oracle vs OTP 29.0.1.
//!
//! `crypto:hash_equals/2` (OTP 25+) is the constant-time binary comparison
//! used by `Plug.Crypto.MessageVerifier` / `Phoenix.Token` to check a
//! recomputed HMAC against a user-supplied token without leaking, via timing,
//! where the two first differ.
//!
//! These goldens were captured from OTP 29.0.1 (`mise.toml`-pinned):
//!
//! ```erlang
//! crypto:hash_equals(<<1,2,3>>, <<1,2,3>>).   %% => true
//! crypto:hash_equals(<<1,2,3>>, <<1,2,4>>).   %% => false
//! crypto:hash_equals(<<>>, <<>>).             %% => true
//! catch crypto:hash_equals(<<1,2,3>>, <<1,2>>).  %% => {'EXIT',{badarg,...}}
//! catch crypto:hash_equals(<<1,2,3>>, [1,2,3]).  %% => {'EXIT',{badarg,...}}
//! ```
//!
//! The test drives the BIF through the registered [`BifTable`] -- the same
//! dispatch path the interpreter uses -- so it also proves the BIF is wired
//! into the registry, not merely importable.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

fn bin(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}

fn call(table: &BifTable, args: &[Term]) -> Result<Term, Exception> {
    let bif_ref = table
        .lookup("crypto", "hash_equals", args.len() as u32)
        .expect("crypto:hash_equals/2 must be registered");
    table.dispatch(bif_ref, args).map(|br| match br {
        NativeOutcome::Return(t) => t,
        _ => unreachable!("crypto:hash_equals/2 is synchronous, non-HO"),
    })
}

fn is_atom(t: &Term, name: &str) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == name)
}

fn is_badarg(exc: &Exception) -> bool {
    matches!(exc.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg")
}

/// Equal binaries -> `true`; same-length differing -> `false`. Matches OTP.
#[test]
fn equal_and_differing_match_otp() {
    let table = BifTable::new();
    assert!(
        is_atom(
            &call(&table, &[bin(&[1, 2, 3]), bin(&[1, 2, 3])]).unwrap(),
            "true"
        ),
        "<<1,2,3>> == <<1,2,3>> is true (OTP)"
    );
    assert!(
        is_atom(
            &call(&table, &[bin(&[1, 2, 3]), bin(&[1, 2, 4])]).unwrap(),
            "false"
        ),
        "<<1,2,3>> vs <<1,2,4>> is false (OTP)"
    );
    // A difference in the first byte is still `false` (no early exit).
    assert!(is_atom(
        &call(&table, &[bin(&[9, 2, 3]), bin(&[1, 2, 3])]).unwrap(),
        "false"
    ));
    // Two empty binaries are equal.
    assert!(is_atom(
        &call(&table, &[bin(&[]), bin(&[])]).unwrap(),
        "true"
    ));
}

/// A 32-byte HMAC-shaped comparand: equal vs a single flipped last byte.
/// This is the realistic Phoenix.Token / Plug.Crypto shape.
#[test]
fn hmac_sized_comparison_matches_otp() {
    let table = BifTable::new();
    let mac: Vec<u8> = (0u8..32).collect();
    let mut tampered = mac.clone();
    *tampered.last_mut().unwrap() ^= 0x01;
    assert!(is_atom(
        &call(&table, &[bin(&mac), bin(&mac)]).unwrap(),
        "true"
    ));
    assert!(is_atom(
        &call(&table, &[bin(&mac), bin(&tampered)]).unwrap(),
        "false"
    ));
}

/// Size mismatch raises `error:badarg` -- it does NOT return `false`.
/// (OTP NIF: `s1.size != s2.size -> goto err -> enif_make_badarg`.)
#[test]
fn size_mismatch_raises_badarg_like_otp() {
    let table = BifTable::new();
    let err = call(&table, &[bin(&[1, 2, 3]), bin(&[1, 2])])
        .expect_err("size mismatch must raise badarg, not return false");
    assert!(
        is_badarg(&err),
        "size mismatch is error:badarg, got {err:?}"
    );
}

/// A non-binary argument raises `error:badarg`. OTP inspects `binary()`, not
/// `iodata()` -- a list `[1,2,3]` is not flattened, it raises.
#[test]
fn non_binary_arg_raises_badarg_like_otp() {
    let table = BifTable::new();
    let iolist = Term::cons(
        Term::int(1),
        Term::cons(Term::int(2), Term::cons(Term::int(3), Term::nil())),
    );
    let err = call(&table, &[bin(&[1, 2, 3]), iolist])
        .expect_err("non-binary (iolist) arg must raise badarg, not be flattened");
    assert!(
        is_badarg(&err),
        "non-binary arg is error:badarg, got {err:?}"
    );

    let atom_arg = Term::atom(Atom::from_utf8(b"not_a_binary").unwrap());
    let err2 = call(&table, &[atom_arg, bin(&[1, 2, 3])])
        .expect_err("non-binary first arg must raise badarg");
    assert!(
        is_badarg(&err2),
        "non-binary arg is error:badarg, got {err2:?}"
    );
}
