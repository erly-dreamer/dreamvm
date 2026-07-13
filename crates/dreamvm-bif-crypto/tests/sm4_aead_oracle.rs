//! OTP 29.0.1 differentials for SM4-GCM and SM4-CCM.
//!
//! OTP discovers both ciphers through its OpenSSL 3 provider. The expected
//! bytes and structured errors below were captured from the `mise.toml`-pinned
//! runtime and checked against `lib/crypto/c_src/aead.c`.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

const KEY: &[u8; 16] = &[0; 16];
const IV12: &[u8; 12] = &[0; 12];
const PLAINTEXT: &[u8] = &[1, 2, 3];
const AAD: &[u8] = b"aad";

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

fn charlist(value: &str) -> Term {
    list(value.bytes().map(|byte| Term::int(byte as i64)))
}

fn aead_error(id: &str, line: i64, message: &str) -> Term {
    Term::tuple(vec![
        atom(id),
        Term::tuple(vec![charlist("aead.c"), Term::int(line)]),
        charlist(message),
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

fn bytes(term: &Term) -> Vec<u8> {
    match term.view() {
        ReprView::Binary(value) => value.to_vec(),
        other => panic!("expected binary, got {other:?}"),
    }
}

fn ct_and_tag(term: Term) -> (Vec<u8>, Vec<u8>) {
    let ReprView::Tuple(parts) = term.view() else {
        panic!("expected {{ciphertext, tag}} tuple")
    };
    assert_eq!(parts.len(), 2);
    (bytes(&parts[0]), bytes(&parts[1]))
}

fn aead_encrypt(
    table: &BifTable,
    cipher: &str,
    key: &[u8],
    iv: &[u8],
    tag_len: Option<i64>,
) -> Result<Term, Exception> {
    let mut args = vec![atom(cipher), bin(key), bin(iv), bin(PLAINTEXT), bin(AAD)];
    if let Some(tag_len) = tag_len {
        args.push(Term::int(tag_len));
    }
    args.push(atom("true"));
    dispatch(table, "crypto_one_time_aead", &args)
}

fn aead_decrypt(
    table: &BifTable,
    cipher: &str,
    iv: &[u8],
    ciphertext: &[u8],
    tag: &[u8],
) -> Result<Term, Exception> {
    dispatch(
        table,
        "crypto_one_time_aead",
        &[
            atom(cipher),
            bin(KEY),
            bin(iv),
            bin(ciphertext),
            bin(AAD),
            bin(tag),
            atom("false"),
        ],
    )
}

fn assert_error(result: Result<Term, Exception>, expected: Term) {
    let error = result.expect_err("call must raise");
    assert_eq!(error.value, expected);
}

fn list_contains_atom(list: &Term, expected: &str) -> bool {
    let mut cursor = list;
    loop {
        match cursor.view() {
            ReprView::Nil => return false,
            ReprView::Cons(head, tail) => {
                if matches!(head.view(), ReprView::Atom(value) if value.atom().as_str() == expected)
                {
                    return true;
                }
                cursor = tail;
            }
            other => panic!("supports(ciphers) returned an improper list: {other:?}"),
        }
    }
}

fn map_value<'a>(map: &'a Term, key: &str) -> &'a Term {
    let ReprView::Map(entries) = map.view() else {
        panic!("expected map")
    };
    entries
        .as_slice()
        .iter()
        .find_map(|(entry_key, value)| {
            matches!(entry_key.view(), ReprView::Atom(atom) if atom.atom().as_str() == key)
                .then_some(value)
        })
        .unwrap_or_else(|| panic!("map contains {key}"))
}

#[test]
fn supports_advertises_only_the_implemented_sm4_aead_modes() {
    let table = BifTable::new();
    let ciphers = dispatch(&table, "supports", &[atom("ciphers")]).unwrap();

    assert!(list_contains_atom(&ciphers, "sm4_gcm"));
    assert!(list_contains_atom(&ciphers, "sm4_ccm"));
}

#[test]
fn cipher_info_describes_sm4_aead_modes_like_otp() {
    let table = BifTable::new();

    for (cipher, mode) in [("sm4_gcm", "gcm_mode"), ("sm4_ccm", "ccm_mode")] {
        let info = dispatch(&table, "cipher_info", &[atom(cipher)]).unwrap();
        assert!(
            matches!(map_value(&info, "type").view(), ReprView::Atom(value) if value.atom().as_str() == "undefined")
        );
        assert!(
            matches!(map_value(&info, "mode").view(), ReprView::Atom(value) if value.atom().as_str() == mode)
        );
        assert!(
            matches!(map_value(&info, "prop_aead").view(), ReprView::Atom(value) if value.atom().as_str() == "true")
        );
        assert!(matches!(
            map_value(&info, "key_length").view(),
            ReprView::Int(16)
        ));
        assert!(matches!(
            map_value(&info, "iv_length").view(),
            ReprView::Int(12)
        ));
        assert!(matches!(
            map_value(&info, "block_size").view(),
            ReprView::Int(1)
        ));
    }
}

#[test]
fn sm4_gcm_default_tag_matches_otp_and_decrypts() {
    let table = BifTable::new();
    let (ciphertext, tag) =
        ct_and_tag(aead_encrypt(&table, "sm4_gcm", KEY, IV12, None).expect("SM4-GCM encrypts"));

    assert_eq!(ciphertext, [0x7c, 0xe0, 0xa9]);
    assert_eq!(
        tag,
        [
            0x41, 0x37, 0x3c, 0xac, 0x55, 0xf6, 0x64, 0xaf, 0x8f, 0xb1, 0x45, 0x1e, 0xa2, 0xf8,
            0x85, 0x96,
        ]
    );
    assert_eq!(
        bytes(&aead_decrypt(&table, "sm4_gcm", IV12, &ciphertext, &tag).unwrap()),
        PLAINTEXT
    );
}

#[test]
fn sm4_gcm_supports_variable_iv_and_tag_lengths() {
    let table = BifTable::new();
    let iv8 = [1, 2, 3, 4, 5, 6, 7, 8];
    let (ciphertext, tag) =
        ct_and_tag(aead_encrypt(&table, "sm4_gcm", KEY, &iv8, Some(8)).expect("SM4-GCM encrypts"));

    assert_eq!(ciphertext, [0x19, 0x61, 0x48]);
    assert_eq!(tag, [0x38, 0x90, 0x22, 0xd4, 0x31, 0x36, 0x07, 0x21]);
    assert_eq!(
        bytes(&aead_decrypt(&table, "sm4_gcm", &iv8, &ciphertext, &tag).unwrap()),
        PLAINTEXT
    );

    let (one_byte_iv_ct, _) =
        ct_and_tag(aead_encrypt(&table, "sm4_gcm", KEY, &[0], Some(1)).unwrap());
    assert_eq!(one_byte_iv_ct.len(), PLAINTEXT.len());

    assert_error(
        aead_encrypt(&table, "sm4_gcm", KEY, &[], None),
        aead_error("badarg", 276, "Bad IV length"),
    );
    for invalid_tag_len in [0, 17] {
        assert_error(
            aead_encrypt(&table, "sm4_gcm", KEY, IV12, Some(invalid_tag_len)),
            aead_error("error", 327, "Can't get Tag"),
        );
    }
}

#[test]
fn sm4_ccm_default_and_short_tags_match_otp() {
    let table = BifTable::new();
    let (ciphertext, tag) =
        ct_and_tag(aead_encrypt(&table, "sm4_ccm", KEY, IV12, None).expect("SM4-CCM encrypts"));

    assert_eq!(ciphertext, [0x7c, 0x74, 0x4d]);
    assert_eq!(
        tag,
        [
            0xee, 0x1b, 0xe5, 0xf4, 0xca, 0xca, 0x71, 0x64, 0x87, 0x72, 0xc5, 0x5b, 0x60, 0x91,
            0x7a, 0x84,
        ]
    );
    assert_eq!(
        bytes(&aead_decrypt(&table, "sm4_ccm", IV12, &ciphertext, &tag).unwrap()),
        PLAINTEXT
    );

    let (short_ct, short_tag) =
        ct_and_tag(aead_encrypt(&table, "sm4_ccm", KEY, IV12, Some(4)).unwrap());
    assert_eq!(short_ct, [0x7c, 0x74, 0x4d]);
    assert_eq!(short_tag, [0x13, 0x4b, 0xd9, 0x93]);
}

#[test]
fn sm4_ccm_enforces_nonce_and_tag_constraints() {
    let table = BifTable::new();

    for nonce_len in [7, 13] {
        let nonce = vec![0; nonce_len];
        assert!(aead_encrypt(&table, "sm4_ccm", KEY, &nonce, Some(16)).is_ok());
    }
    for nonce_len in [6, 14] {
        let nonce = vec![0; nonce_len];
        assert_error(
            aead_encrypt(&table, "sm4_ccm", KEY, &nonce, Some(16)),
            aead_error("badarg", 276, "Bad IV length"),
        );
    }

    for valid_tag_len in [4, 6, 8, 10, 12, 14, 16] {
        assert!(aead_encrypt(&table, "sm4_ccm", KEY, IV12, Some(valid_tag_len)).is_ok());
    }
    for invalid_tag_len in [0, 1, 3, 5, 17] {
        assert_error(
            aead_encrypt(&table, "sm4_ccm", KEY, IV12, Some(invalid_tag_len)),
            aead_error("badarg", 281, "Can't set tag"),
        );
    }
}

#[test]
fn sm4_ccm_supports_long_aad_and_iodata_tags() {
    let table = BifTable::new();
    let aad = vec![0xaa; 0xff00];
    let encrypted = dispatch(
        &table,
        "crypto_one_time_aead",
        &[
            atom("sm4_ccm"),
            bin(KEY),
            bin(IV12),
            bin(PLAINTEXT),
            bin(&aad),
            Term::int(16),
            atom("true"),
        ],
    )
    .expect("CCM uses the six-byte AAD length encoding");
    let (ciphertext, tag) = ct_and_tag(encrypted);
    assert_eq!(ciphertext, [0x7c, 0x74, 0x4d]);
    assert_eq!(
        tag,
        [
            0x4c, 0xa6, 0x68, 0x15, 0xf3, 0x40, 0x25, 0x41, 0xa8, 0x93, 0x08, 0x1f, 0x3b, 0x06,
            0x85, 0x29,
        ]
    );

    let tag_iodata = list([bin(&tag)]);
    let decrypted = dispatch(
        &table,
        "crypto_one_time_aead",
        &[
            atom("sm4_ccm"),
            bin(KEY),
            bin(IV12),
            bin(&ciphertext),
            bin(&aad),
            tag_iodata,
            atom("false"),
        ],
    )
    .expect("DecryptTag accepts iodata");
    assert_eq!(bytes(&decrypted), PLAINTEXT);
}

#[test]
fn sm4_ccm_enforces_the_nonce_dependent_message_limit() {
    let table = BifTable::new();
    let nonce = [0; 13];
    let call = |message_len| {
        dispatch(
            &table,
            "crypto_one_time_aead",
            &[
                atom("sm4_ccm"),
                bin(KEY),
                bin(&nonce),
                bin(&vec![0; message_len]),
                bin(&[]),
                Term::int(16),
                atom("true"),
            ],
        )
    };

    let (ciphertext, _) = ct_and_tag(call(65_535).expect("L=2 accepts 65535 bytes"));
    assert_eq!(ciphertext.len(), 65_535);
    assert_error(call(65_536), aead_error("badarg", 310, "Can't set in-text"));
}

#[test]
fn sm4_aead_rejects_wrong_keys_and_authentication_tags_like_otp() {
    let table = BifTable::new();

    for cipher in ["sm4_gcm", "sm4_ccm"] {
        assert_error(
            aead_encrypt(&table, cipher, &[0; 15], IV12, None),
            aead_error("badarg", 215, "Unknown cipher or invalid key size"),
        );

        let (ciphertext, mut tag) =
            ct_and_tag(aead_encrypt(&table, cipher, KEY, IV12, None).unwrap());
        tag[0] ^= 1;
        let result = aead_decrypt(&table, cipher, IV12, &ciphertext, &tag).unwrap();
        assert!(matches!(result.view(), ReprView::Atom(value) if value.atom().as_str() == "error"));
    }

    let (ciphertext, _) = ct_and_tag(aead_encrypt(&table, "sm4_gcm", KEY, IV12, None).unwrap());
    let result = aead_decrypt(&table, "sm4_gcm", IV12, &ciphertext, &[]).unwrap();
    assert!(matches!(result.view(), ReprView::Atom(value) if value.atom().as_str() == "error"));
}

#[test]
fn sm4_aead_modes_are_rejected_by_non_aead_entry_points() {
    let table = BifTable::new();

    for cipher in ["sm4_gcm", "sm4_ccm"] {
        let error = dispatch(
            &table,
            "crypto_init",
            &[atom(cipher), bin(KEY), bin(IV12), atom("true")],
        )
        .expect_err("crypto_init rejects AEAD modes");
        let ReprView::Tuple(parts) = error.value.view() else {
            panic!("crypto_init returns OTP's structured badarg")
        };
        assert!(
            matches!(parts[0].view(), ReprView::Atom(value) if value.atom().as_str() == "badarg")
        );

        let error = dispatch(
            &table,
            "crypto_one_time",
            &[
                atom(cipher),
                bin(KEY),
                bin(IV12),
                bin(PLAINTEXT),
                atom("true"),
            ],
        )
        .expect_err("crypto_one_time rejects AEAD modes");
        assert!(
            matches!(error.value.view(), ReprView::Atom(value) if value.atom().as_str() == "badarg")
        );
    }
}
