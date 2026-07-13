//! OTP 29.0.1 vectors for X448 key generation and agreement.

#![cfg(feature = "c-openssl")]

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprOwned, Term};
use erly_symbols::Atom;

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

fn bin(bytes: impl Into<Vec<u8>>) -> Term {
    Term::binary(bytes.into())
}

fn dispatch(table: &BifTable, name: &str, args: &[Term]) -> Term {
    let bif = table
        .lookup("crypto", name, args.len() as u32)
        .unwrap_or_else(|| panic!("crypto:{name}/{} is registered", args.len()));
    match table.dispatch(bif, args).expect("X448 operation succeeds") {
        NativeOutcome::Return(term) => term,
        other => panic!("crypto:{name} returned {other:?}"),
    }
}

fn dispatch_error(table: &BifTable, name: &str, args: &[Term]) -> Exception {
    let bif = table
        .lookup("crypto", name, args.len() as u32)
        .unwrap_or_else(|| panic!("crypto:{name}/{} is registered", args.len()));
    table
        .dispatch(bif, args)
        .expect_err("malformed X448 input is rejected")
}

fn bytes(term: Term) -> Vec<u8> {
    match term.into_repr_owned() {
        ReprOwned::Binary(bytes) => bytes,
        other => panic!("expected binary, got {other:?}"),
    }
}

fn pair(term: Term) -> (Vec<u8>, Vec<u8>) {
    match term.into_repr_owned() {
        ReprOwned::Tuple(parts) if parts.len() == 2 => {
            let mut parts = parts.into_iter();
            (bytes(parts.next().unwrap()), bytes(parts.next().unwrap()))
        }
        other => panic!("expected key pair, got {other:?}"),
    }
}

fn unhex(value: &str) -> Vec<u8> {
    value
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).expect("valid hex"))
        .collect()
}

#[test]
fn fixed_private_keys_match_otp_and_derive_the_same_secret() {
    let table = BifTable::new();
    let a_private: Vec<u8> = (0..56).collect();
    let b_private: Vec<u8> = (56..112).collect();

    let (a_public, a_roundtrip) = pair(dispatch(
        &table,
        "generate_key",
        &[atom("ecdh"), atom("x448"), bin(a_private.clone())],
    ));
    let (b_public, b_roundtrip) = pair(dispatch(
        &table,
        "generate_key",
        &[atom("ecdh"), atom("x448"), bin(b_private.clone())],
    ));

    assert_eq!(a_roundtrip, a_private);
    assert_eq!(b_roundtrip, b_private);
    assert_eq!(
        a_public,
        unhex(
            "3C6FD1D02960E0D9E93308FC65736141C30DB307977F81B7B10996E51E53F573\
             E5C86621205FF491209D3B7CD7933428177BA4DEFAE14DC1"
        )
    );
    assert_eq!(
        b_public,
        unhex(
            "0ED67B03D17AEB25A19D66518441E746220D612819248CBF65A7D05D1513FF15\
             032BAD4A001434AEF7354EBCC4F9ED6708E484EA8BB645A9"
        )
    );

    let a_shared = bytes(dispatch(
        &table,
        "compute_key",
        &[
            atom("ecdh"),
            bin(b_public.clone()),
            bin(a_private),
            atom("x448"),
        ],
    ));
    let b_shared = bytes(dispatch(
        &table,
        "compute_key",
        &[atom("ecdh"), bin(a_public), bin(b_private), atom("x448")],
    ));
    assert_eq!(a_shared, b_shared);
    assert_eq!(
        a_shared,
        unhex(
            "A0D671860A4EDFA81BA07BD639E3952857B3C23D3707A57A8388EB846F8280E6\
             21776A93074DFC076E7A8A3FFE038609A582B8E0F2327B84"
        )
    );
}

#[test]
fn malformed_key_lengths_raise_badarg() {
    let table = BifTable::new();

    let generate = dispatch_error(
        &table,
        "generate_key",
        &[atom("ecdh"), atom("x448"), bin(vec![0; 55])],
    );
    let compute = dispatch_error(
        &table,
        "compute_key",
        &[
            atom("ecdh"),
            bin(vec![0; 55]),
            bin(vec![0; 56]),
            atom("x448"),
        ],
    );

    assert!(matches!(
        generate.value.into_repr_owned(),
        ReprOwned::Atom(atom) if atom.atom().as_str() == "badarg"
    ));
    assert!(matches!(
        compute.value.into_repr_owned(),
        ReprOwned::Atom(atom) if atom.atom().as_str() == "badarg"
    ));
}
