#![cfg(not(feature = "term-heap-kernel-migration"))]

//! OTP 29.0.5 differentials for block-cipher padding and finalization.
//!
//! The expected bytes and error tuples come from the `crypto_init`,
//! `crypto_update`, and `crypto_final` paths in OTP's
//! `lib/crypto/c_src/api_ng.c`. The byte vectors were also captured from the
//! `mise.toml`-pinned runtime.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

const KEY: &[u8; 16] = &[0; 16];
const IV: &[u8; 16] = &[0; 16];

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

fn bin(bytes: &[u8]) -> Term {
    Term::binary(bytes.to_vec())
}

fn list(items: impl IntoIterator<Item = Term>) -> Term {
    let items: Vec<_> = items.into_iter().collect();
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

fn option(name: &str, value: &str) -> Term {
    Term::tuple(vec![atom(name), atom(value)])
}

fn options(encrypt: bool, padding: &str) -> Term {
    list([
        option("encrypt", if encrypt { "true" } else { "false" }),
        option("padding", padding),
    ])
}

fn dispatch(table: &BifTable, name: &str, args: &[Term]) -> Result<Term, Exception> {
    let bif = table
        .lookup("crypto", name, args.len() as u32)
        .unwrap_or_else(|| panic!("crypto:{name}/{} is registered", args.len()));
    table.dispatch(bif, args).map(|outcome| match outcome {
        NativeOutcome::Return(term) => term,
        other => panic!("crypto:{name} returned non-synchronous outcome {other:?}"),
    })
}

fn bytes(term: Term) -> Vec<u8> {
    match term.view() {
        ReprView::Binary(value) => value.to_vec(),
        other => panic!("expected a binary, got {other:?}"),
    }
}

fn init(table: &BifTable, encrypt: bool, padding: &str) -> Term {
    dispatch(
        table,
        "crypto_init",
        &[
            atom("aes_128_cbc"),
            bin(KEY),
            bin(IV),
            options(encrypt, padding),
        ],
    )
    .expect("supported padding initializes")
}

fn charlist(value: &str) -> Term {
    list(value.bytes().map(|byte| Term::int(byte as i64)))
}

fn crypto_error(id: &str, line: i64, message: &str) -> Term {
    Term::tuple(vec![
        atom(id),
        Term::tuple(vec![charlist("api_ng.c"), Term::int(line)]),
        charlist(message),
    ])
}

fn assert_error(result: Result<Term, Exception>, expected: Term) {
    let error = result.expect_err("call must raise");
    assert_eq!(error.value, expected);
}

#[test]
fn pkcs_padding_emits_and_removes_the_final_block() {
    let table = BifTable::new();
    let plaintext = [1, 2, 3];
    let expected = [
        193, 179, 146, 124, 103, 81, 44, 50, 226, 217, 71, 231, 140, 211, 210, 41,
    ];

    let encrypt = init(&table, true, "pkcs_padding");
    assert!(
        bytes(dispatch(&table, "crypto_update", &[encrypt.clone(), bin(&plaintext)]).unwrap())
            .is_empty()
    );
    assert_eq!(
        bytes(dispatch(&table, "crypto_final", &[encrypt]).unwrap()),
        expected
    );

    let decrypt = init(&table, false, "pkcs_padding");
    assert!(
        bytes(dispatch(&table, "crypto_update", &[decrypt.clone(), bin(&expected)]).unwrap())
            .is_empty()
    );
    assert_eq!(
        bytes(dispatch(&table, "crypto_final", &[decrypt]).unwrap()),
        plaintext
    );
}

#[test]
fn pkcs_decrypt_holds_the_last_block_until_finalization() {
    let table = BifTable::new();
    let plaintext = b"0123456789abcdefthree";
    let ciphertext = bytes(
        dispatch(
            &table,
            "crypto_one_time",
            &[
                atom("aes_128_cbc"),
                bin(KEY),
                bin(IV),
                bin(plaintext),
                options(true, "pkcs_padding"),
            ],
        )
        .expect("PKCS encryption succeeds"),
    );
    assert_eq!(ciphertext.len(), 32);

    let decrypt = init(&table, false, "pkcs_padding");
    let first = bytes(
        dispatch(
            &table,
            "crypto_update",
            &[decrypt.clone(), bin(&ciphertext[..16])],
        )
        .unwrap(),
    );
    let second = bytes(
        dispatch(
            &table,
            "crypto_update",
            &[decrypt.clone(), bin(&ciphertext[16..])],
        )
        .unwrap(),
    );
    let final_bytes = bytes(dispatch(&table, "crypto_final", &[decrypt]).unwrap());

    assert!(first.is_empty());
    assert_eq!(second, &plaintext[..16]);
    assert_eq!(final_bytes, &plaintext[16..]);
}

#[test]
fn pkcs_padding_uses_the_selected_ciphers_block_size() {
    let table = BifTable::new();
    let key = [0; 24];
    let iv = [0; 8];
    let plaintext = [1, 2, 3];
    let encrypt = dispatch(
        &table,
        "crypto_init",
        &[
            atom("des_ede3_cbc"),
            bin(&key),
            bin(&iv),
            options(true, "pkcs_padding"),
        ],
    )
    .unwrap();
    assert!(
        bytes(dispatch(&table, "crypto_update", &[encrypt.clone(), bin(&plaintext)]).unwrap())
            .is_empty()
    );
    let ciphertext = bytes(dispatch(&table, "crypto_final", &[encrypt]).unwrap());
    assert_eq!(ciphertext.len(), 8);

    let decrypt = dispatch(
        &table,
        "crypto_init",
        &[
            atom("des_ede3_cbc"),
            bin(&key),
            bin(&iv),
            options(false, "pkcs_padding"),
        ],
    )
    .unwrap();
    assert!(
        bytes(
            dispatch(
                &table,
                "crypto_update",
                &[decrypt.clone(), bin(&ciphertext)]
            )
            .unwrap()
        )
        .is_empty()
    );
    assert_eq!(
        bytes(dispatch(&table, "crypto_final", &[decrypt]).unwrap()),
        plaintext
    );
}

#[test]
fn zero_padding_is_retained_by_decryption() {
    let table = BifTable::new();
    let plaintext = [1, 2, 3];
    let expected = [
        150, 60, 204, 246, 60, 150, 192, 245, 164, 145, 122, 239, 149, 70, 139, 183,
    ];

    let encrypt = init(&table, true, "zero");
    assert!(
        bytes(dispatch(&table, "crypto_update", &[encrypt.clone(), bin(&plaintext)]).unwrap())
            .is_empty()
    );
    assert_eq!(
        bytes(dispatch(&table, "crypto_final", &[encrypt]).unwrap()),
        expected
    );

    let decrypt = init(&table, false, "zero");
    let decrypted =
        bytes(dispatch(&table, "crypto_update", &[decrypt.clone(), bin(&expected)]).unwrap());
    assert_eq!(&decrypted[..3], plaintext);
    assert!(decrypted[3..].iter().all(|byte| *byte == 0));
    assert!(bytes(dispatch(&table, "crypto_final", &[decrypt]).unwrap()).is_empty());
}

#[test]
fn random_padding_fills_only_the_incomplete_block() {
    let table = BifTable::new();
    let plaintext = [1, 2, 3];
    let encrypt = init(&table, true, "random");

    assert!(
        bytes(dispatch(&table, "crypto_update", &[encrypt.clone(), bin(&plaintext)]).unwrap())
            .is_empty()
    );
    let ciphertext = bytes(dispatch(&table, "crypto_final", &[encrypt]).unwrap());
    assert_eq!(ciphertext.len(), 16);

    let decrypt = init(&table, false, "random");
    let decrypted = bytes(
        dispatch(
            &table,
            "crypto_update",
            &[decrypt.clone(), bin(&ciphertext)],
        )
        .unwrap(),
    );
    assert_eq!(&decrypted[..3], plaintext);
    assert_eq!(decrypted.len(), 16);
    assert!(bytes(dispatch(&table, "crypto_final", &[decrypt]).unwrap()).is_empty());

    let aligned = init(&table, true, "random");
    assert_eq!(
        bytes(dispatch(&table, "crypto_update", &[aligned.clone(), bin(&[0; 16])],).unwrap(),)
            .len(),
        16
    );
    assert!(bytes(dispatch(&table, "crypto_final", &[aligned]).unwrap()).is_empty());
}

#[test]
fn explicit_none_rejects_a_dangling_block_but_default_discards_it() {
    let table = BifTable::new();
    let explicit_none = init(&table, true, "none");
    assert!(
        bytes(
            dispatch(
                &table,
                "crypto_update",
                &[explicit_none.clone(), bin(&[1, 2, 3])]
            )
            .unwrap()
        )
        .is_empty()
    );
    assert_error(
        dispatch(&table, "crypto_final", &[explicit_none]),
        crypto_error("error", 608, "Padding 'none' but unfilled last block"),
    );

    let decrypt_none = init(&table, false, "none");
    assert!(
        bytes(
            dispatch(
                &table,
                "crypto_update",
                &[decrypt_none.clone(), bin(&[1, 2, 3])]
            )
            .unwrap()
        )
        .is_empty()
    );
    assert_error(
        dispatch(&table, "crypto_final", &[decrypt_none]),
        crypto_error("error", 636, "Can't finalize"),
    );

    let default = dispatch(
        &table,
        "crypto_init",
        &[atom("aes_128_cbc"), bin(KEY), bin(IV), atom("true")],
    )
    .unwrap();
    assert!(
        bytes(dispatch(&table, "crypto_update", &[default.clone(), bin(&[1, 2, 3])]).unwrap())
            .is_empty()
    );
    assert!(bytes(dispatch(&table, "crypto_final", &[default]).unwrap()).is_empty());
}

#[test]
fn invalid_pkcs_ciphertext_raises_the_otp_finalization_error() {
    let table = BifTable::new();
    let decrypt = init(&table, false, "pkcs_padding");
    assert!(
        bytes(dispatch(&table, "crypto_update", &[decrypt.clone(), bin(&[0; 16])]).unwrap())
            .is_empty()
    );
    assert_error(
        dispatch(&table, "crypto_final", &[decrypt]),
        crypto_error("error", 636, "Can't finalize"),
    );
}

#[test]
fn cipher_options_follow_otp_validation() {
    let table = BifTable::new();
    let call = |opts| {
        dispatch(
            &table,
            "crypto_init",
            &[atom("aes_128_cbc"), bin(KEY), bin(IV), opts],
        )
    };

    for valid in [atom("true"), atom("false"), atom("undefined"), Term::nil()] {
        assert!(call(valid).is_ok());
    }

    assert_error(
        call(atom("invalid")),
        crypto_error("badarg", 122, "Options are not a boolean or a proper list"),
    );
    assert_error(
        call(list([atom("invalid")])),
        crypto_error("badarg", 141, "Options must be a property list!"),
    );
    assert_error(
        call(list([option("unknown", "true")])),
        crypto_error("badarg", 176, "Bad tag in option: unknown"),
    );
    assert_error(
        call(list([option("encrypt", "invalid")])),
        crypto_error("badarg", 154, "The 'encrypt' option must be a boolean!"),
    );
    assert_error(
        call(list([option("padding", "invalid")])),
        crypto_error("badarg", 170, "Bad 'padding' option value"),
    );
    assert_error(
        call(list([
            option("encrypt", "true"),
            option("encrypt", "false"),
        ])),
        crypto_error("badarg", 146, "'encrypt' option is present more than once!"),
    );
    assert_error(
        call(list([option("padding", "none"), option("padding", "zero")])),
        crypto_error(
            "badarg",
            159,
            "The 'padding' option is present more than once!",
        ),
    );

    let improper = Term::cons(option("encrypt", "true"), atom("tail"));
    assert_error(
        call(improper),
        crypto_error("badarg", 122, "Options are not a boolean or a proper list"),
    );
}

#[test]
fn one_time_padding_uses_the_same_finalization_contract() {
    let table = BifTable::new();
    let plaintext = [1, 2, 3];

    for padding in ["pkcs_padding", "zero", "random"] {
        let ciphertext = bytes(
            dispatch(
                &table,
                "crypto_one_time",
                &[
                    atom("aes_128_cbc"),
                    bin(KEY),
                    bin(IV),
                    bin(&plaintext),
                    options(true, padding),
                ],
            )
            .expect("padding encryption succeeds"),
        );
        assert_eq!(ciphertext.len(), 16);

        let decrypted = bytes(
            dispatch(
                &table,
                "crypto_one_time",
                &[
                    atom("aes_128_cbc"),
                    bin(KEY),
                    bin(IV),
                    bin(&ciphertext),
                    options(false, padding),
                ],
            )
            .expect("padding decryption succeeds"),
        );
        if padding == "pkcs_padding" {
            assert_eq!(decrypted, plaintext);
        } else {
            assert_eq!(&decrypted[..3], plaintext);
            assert_eq!(decrypted.len(), 16);
        }
    }
}
