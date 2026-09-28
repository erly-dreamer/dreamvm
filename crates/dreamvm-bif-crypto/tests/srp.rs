#![cfg(not(feature = "term-heap-kernel-migration"))]

//! SRP key generation and agreement parity with OTP 29.0.5.
//!
//! The known-answer values come from `lib/crypto/test/crypto_SUITE.erl`
//! (`srp6a_smaller_prime/0`). The small SRP-3 and SRP-6 cases were also
//! evaluated against the pinned runtime. These tests exercise the public
//! `crypto:generate_key/{2,3}` and `crypto:compute_key/4` shapes, rather than
//! DREAM-only helper functions.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprOwned, Term};
use erly_symbols::Atom;

fn atom(name: &str) -> Term {
    Term::atom(name.parse::<Atom>().expect("valid atom"))
}

fn binary(bytes: impl Into<Vec<u8>>) -> Term {
    Term::binary(bytes.into())
}

fn list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

fn tuple(items: Vec<Term>) -> Term {
    Term::tuple(items)
}

#[cfg(feature = "c-openssl")]
fn hex(value: &str) -> Vec<u8> {
    let compact: String = value.chars().filter(|c| !c.is_whitespace()).collect();
    (0..compact.len())
        .step_by(2)
        .map(|offset| u8::from_str_radix(&compact[offset..offset + 2], 16).unwrap())
        .collect()
}

fn call(table: &BifTable, name: &str, args: &[Term]) -> Result<Term, Exception> {
    let bif = table
        .lookup("crypto", name, args.len() as u32)
        .unwrap_or_else(|| panic!("crypto:{name}/{} registered", args.len()));
    table.dispatch(bif, args).map(|outcome| match outcome {
        NativeOutcome::Return(term) => term,
        other => panic!("crypto:{name}/{} returned {other:?}", args.len()),
    })
}

#[cfg(feature = "c-openssl")]
fn tuple2(term: Term) -> (Term, Term) {
    match term.into_repr_owned() {
        ReprOwned::Tuple(items) if items.len() == 2 => {
            let mut items = items.into_iter();
            (items.next().unwrap(), items.next().unwrap())
        }
        other => panic!("expected two-tuple, got {other:?}"),
    }
}

#[cfg(feature = "c-openssl")]
fn bytes(term: Term) -> Vec<u8> {
    match term.into_repr_owned() {
        ReprOwned::Binary(bytes) => bytes,
        other => panic!("expected binary, got {other:?}"),
    }
}

fn atom_name(term: Term) -> String {
    match term.into_repr_owned() {
        ReprOwned::Atom(atom) => atom.atom().as_str().to_owned(),
        other => panic!("expected atom, got {other:?}"),
    }
}

#[cfg(feature = "c-openssl")]
#[test]
fn srp_6a_matches_the_otp_known_answer_vector() {
    let table = BifTable::new();
    let prime = hex("894B645E89E1535BBDAD5B8B290650530801B18EBFBF5E8FAB3C82872A3E9BB7");
    let generator = hex("07");
    let verifier = hex("867401D5DE10964768184EAF246B322760C847604075FA66A44239078428BCA5");
    let user_private = hex("C49F832EE8D67ECF9E7F2785EB0622D8B3FE2344C00F96E1AEF4103CA44D51F9");
    let host_private = hex("6C78CCEAAEC15E69068A87795B2A20ED7B45CFC5A254EBE2F17F144A4D99DB18");
    let user_public = hex("2452A57166BBBF690DB77539BAF9C57CD1ED99D5AA15ED925AD9B5C364BBEDFF");
    let host_public = hex("2C0464DE84B91E4963A3546CAC0EFE55F31F49208C3F0AD7EE55F4448F38BA7F");
    let password_key = hex("172A0FC597E40CF1CDF60A3B264B33F906304C59");
    let scrambler = hex("18DE4A002AD05EF464B19AE2B6929F9B1319C7AA");
    let shared = hex("65581B2302580BD26F522A5A421CF969B9CCBCE4051196B034A2A9D22065D848");

    let user_params = tuple(vec![
        atom("user"),
        list(vec![
            binary(generator.clone()),
            binary(prime.clone()),
            atom("6a"),
        ]),
    ]);
    let (actual_user_public, actual_user_private) = tuple2(
        call(
            &table,
            "generate_key",
            &[atom("srp"), user_params, binary(user_private.clone())],
        )
        .unwrap(),
    );
    assert_eq!(bytes(actual_user_public), user_public);
    assert_eq!(bytes(actual_user_private), user_private);

    let host_params = tuple(vec![
        atom("host"),
        list(vec![
            binary(verifier.clone()),
            binary(generator.clone()),
            binary(prime.clone()),
            atom("6a"),
        ]),
    ]);
    let (actual_host_public, actual_host_private) = tuple2(
        call(
            &table,
            "generate_key",
            &[atom("srp"), host_params, binary(host_private.clone())],
        )
        .unwrap(),
    );
    assert_eq!(bytes(actual_host_public), host_public);
    assert_eq!(bytes(actual_host_private), host_private);

    let user_compute_params = tuple(vec![
        atom("user"),
        list(vec![
            binary(password_key),
            binary(prime.clone()),
            binary(generator),
            atom("6a"),
            binary(scrambler.clone()),
        ]),
    ]);
    let user_secret = call(
        &table,
        "compute_key",
        &[
            atom("srp"),
            binary(host_public.clone()),
            tuple(vec![binary(user_public.clone()), binary(user_private)]),
            user_compute_params,
        ],
    )
    .unwrap();
    assert_eq!(bytes(user_secret), shared);

    let host_compute_params = tuple(vec![
        atom("host"),
        list(vec![
            binary(verifier),
            binary(prime),
            atom("6a"),
            binary(scrambler),
        ]),
    ]);
    let host_secret = call(
        &table,
        "compute_key",
        &[
            atom("srp"),
            binary(user_public),
            tuple(vec![binary(host_public), binary(host_private)]),
            host_compute_params,
        ],
    )
    .unwrap();
    assert_eq!(bytes(host_secret), shared);
}

#[cfg(feature = "c-openssl")]
#[test]
fn srp_3_and_6_apply_their_distinct_multiplier_rules() {
    let table = BifTable::new();

    for (version, expected_host_public) in [("3", 12u8), ("6", 5u8)] {
        let user_params = tuple(vec![
            atom("user"),
            list(vec![binary(vec![5]), binary(vec![23]), atom(version)]),
        ]);
        let (user_public, _) = tuple2(
            call(
                &table,
                "generate_key",
                &[atom("srp"), user_params, binary(vec![3])],
            )
            .unwrap(),
        );
        assert_eq!(bytes(user_public), vec![10]);

        let host_params = tuple(vec![
            atom("host"),
            list(vec![
                binary(vec![8]),
                binary(vec![5]),
                binary(vec![23]),
                atom(version),
            ]),
        ]);
        let (host_public, _) = tuple2(
            call(
                &table,
                "generate_key",
                &[atom("srp"), host_params, binary(vec![4])],
            )
            .unwrap(),
        );
        assert_eq!(bytes(host_public), vec![expected_host_public]);

        let user_secret = call(
            &table,
            "compute_key",
            &[
                atom("srp"),
                binary(vec![expected_host_public]),
                tuple(vec![binary(vec![10]), binary(vec![3])]),
                tuple(vec![
                    atom("user"),
                    list(vec![
                        binary(vec![6]),
                        binary(vec![23]),
                        binary(vec![5]),
                        atom(version),
                        binary(vec![2]),
                    ]),
                ]),
            ],
        )
        .unwrap();
        assert_eq!(bytes(user_secret), vec![3]);
    }
}

#[cfg(feature = "c-openssl")]
#[test]
fn srp_generate_key_2_creates_a_32_byte_private_value() {
    let table = BifTable::new();
    let params = tuple(vec![
        atom("user"),
        list(vec![binary(vec![5]), binary(vec![23]), atom("6")]),
    ]);
    let (public, private) = tuple2(call(&table, "generate_key", &[atom("srp"), params]).unwrap());

    assert_eq!(bytes(private).len(), 32);
    assert!(!bytes(public).is_empty());
}

#[cfg(feature = "c-openssl")]
#[test]
fn srp_preserves_function_clause_and_computation_error_distinctions() {
    let table = BifTable::new();

    let malformed = tuple(vec![
        atom("user"),
        list(vec![Term::int(5), binary(vec![23]), atom("6")]),
    ]);
    let malformed_error = call(
        &table,
        "generate_key",
        &[atom("srp"), malformed, binary(vec![3])],
    )
    .expect_err("a non-binary generator misses OTP's guarded SRP clause");
    assert_eq!(atom_name(malformed_error.value), "function_clause");

    let invalid_peer = call(
        &table,
        "compute_key",
        &[
            atom("srp"),
            binary(vec![23]),
            tuple(vec![binary(vec![10]), binary(vec![3])]),
            tuple(vec![
                atom("user"),
                list(vec![
                    binary(vec![6]),
                    binary(vec![23]),
                    binary(vec![5]),
                    atom("6"),
                    binary(vec![2]),
                ]),
            ]),
        ],
    )
    .unwrap();
    assert_eq!(atom_name(invalid_peer), "error");
}

#[test]
fn supports_public_keys_matches_srp_backend_availability() {
    let table = BifTable::new();
    let supported = call(&table, "supports", &[atom("public_keys")]).unwrap();
    let mut cursor = supported;
    let mut names = Vec::new();
    loop {
        match cursor.into_repr_owned() {
            ReprOwned::Nil => break,
            ReprOwned::Cons(head, tail) => {
                names.push(atom_name(head));
                cursor = tail;
            }
            other => panic!("supports(public_keys) returned {other:?}"),
        }
    }
    assert_eq!(
        names.iter().any(|name| name == "srp"),
        cfg!(feature = "c-openssl")
    );
}

#[cfg(not(feature = "c-openssl"))]
#[test]
fn srp_without_openssl_returns_notsup() {
    let table = BifTable::new();

    let generate_error = call(
        &table,
        "generate_key",
        &[
            atom("srp"),
            tuple(vec![
                atom("user"),
                list(vec![binary(vec![5]), binary(vec![23]), atom("6")]),
            ]),
        ],
    )
    .expect_err("default build must not offer variable-time SRP");
    assert_eq!(atom_name(generate_error.value), "notsup");

    let compute_error = call(
        &table,
        "compute_key",
        &[atom("srp"), Term::nil(), Term::nil(), Term::nil()],
    )
    .expect_err("default build must reject SRP before parsing its arguments");
    assert_eq!(atom_name(compute_error.value), "notsup");
}
