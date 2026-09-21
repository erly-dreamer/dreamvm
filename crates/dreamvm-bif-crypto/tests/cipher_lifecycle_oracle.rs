//! OTP 29.0.5 differentials for streaming cipher resource lifecycle.
//!
//! The expected maps, byte vectors, errors, argument lists, and EEP-54
//! metadata were captured from the `mise.toml`-pinned runtime and checked
//! against `lib/crypto/c_src/api_ng.c`.

use dreamvm_bif_crypto::{BifTable, PRIVATE_NIF_REGISTRY};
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

fn dispatch(table: &BifTable, name: &str, args: &[Term]) -> Result<Term, Exception> {
    if name == "hash_init" {
        let bif = PRIVATE_NIF_REGISTRY
            .iter()
            .find(|entry| {
                entry.module == "crypto"
                    && entry.function == "hash_init_nif"
                    && entry.arity == args.len() as u32
            })
            .expect("private NIF crypto:hash_init_nif/1");
        return match (bif.func)(args) {
            NativeOutcome::Return(term) => Ok(term),
            NativeOutcome::Except(exception) => Err(exception),
            other => panic!("crypto:hash_init_nif returned non-synchronous outcome {other:?}"),
        };
    }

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
        other => panic!("expected binary, got {other:?}"),
    }
}

fn map_value<'a>(map: &'a Term, key: &str) -> &'a Term {
    let ReprView::Map(entries) = map.view() else {
        panic!("expected map, got {:?}", map.view())
    };
    entries
        .as_slice()
        .iter()
        .find_map(|(entry_key, value)| {
            matches!(entry_key.view(), ReprView::Atom(value) if value.atom().as_str() == key)
                .then_some(value)
        })
        .unwrap_or_else(|| panic!("map contains {key}"))
}

fn assert_int(map: &Term, key: &str, expected: i64) {
    assert!(matches!(map_value(map, key).view(), ReprView::Int(value) if value == expected));
}

fn assert_atom(map: &Term, key: &str, expected: &str) {
    assert!(
        matches!(map_value(map, key).view(), ReprView::Atom(value) if value.atom().as_str() == expected)
    );
}

fn assert_state_data(
    table: &BifTable,
    state: &Term,
    size: i64,
    padding_size: i64,
    padding_type: &str,
    encrypt: &str,
) {
    let data = dispatch(table, "crypto_get_data", std::slice::from_ref(state)).unwrap();
    assert_int(&data, "size", size);
    assert_int(&data, "padding_size", padding_size);
    assert_atom(&data, "padding_type", padding_type);
    assert_atom(&data, "encrypt", encrypt);
}

fn init(table: &BifTable, padding: &str) -> Term {
    dispatch(
        table,
        "crypto_init",
        &[
            atom("aes_128_cbc"),
            bin(KEY),
            bin(IV),
            list([option("encrypt", "true"), option("padding", padding)]),
        ],
    )
    .unwrap()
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

fn assert_error_info(error: &Exception, expected_arg: Option<i64>, expected_args: &[Term]) {
    let expected_args = list(expected_args.iter().cloned());
    assert_eq!(
        error.top_frame_args.as_deref(),
        Some(&expected_args),
        "crypto wrapper preserves OTP's reported function arguments"
    );
    let info = error
        .top_frame_error_info
        .as_deref()
        .expect("crypto wrapper supplies EEP-54 error_info");
    let expected = expected_arg.map_or_else(|| atom("undefined"), Term::int);
    assert_eq!(map_value(info, "erl_function_arg_num"), &expected);
}

fn assert_crypto_error(
    table: &BifTable,
    name: &str,
    args: &[Term],
    expected_reason: Term,
    expected_arg: Option<i64>,
) {
    assert_crypto_error_with_reported_args(table, name, args, args, expected_reason, expected_arg);
}

fn assert_crypto_error_with_reported_args(
    table: &BifTable,
    name: &str,
    args: &[Term],
    reported_args: &[Term],
    expected_reason: Term,
    expected_arg: Option<i64>,
) {
    let error = dispatch(table, name, args).expect_err("call raises");
    assert_eq!(error.value, expected_reason);
    assert_error_info(&error, expected_arg, reported_args);
}

fn assert_crypto_init_3_error(
    table: &BifTable,
    args: [Term; 3],
    expected_reason: Term,
    expected_arg: Option<i64>,
) {
    // Pinned OTP exposes the synthetic IV in this stack frame even though the
    // public call has arity 3. `{1,2,-1,3}` remaps only the EEP-54 argument
    // number; it does not rewrite the reported argument list.
    let reported_args = [args[0].clone(), args[1].clone(), bin(&[]), args[2].clone()];
    assert_crypto_error_with_reported_args(
        table,
        "crypto_init",
        &args,
        &reported_args,
        expected_reason,
        expected_arg,
    );
}

#[test]
fn crypto_get_data_tracks_size_padding_and_direction() {
    let table = BifTable::new();
    let state = init(&table, "pkcs_padding");

    assert_state_data(&table, &state, 0, -1, "pkcs_padding", "true");
    assert!(
        bytes(dispatch(&table, "crypto_update", &[state.clone(), bin(&[1, 2, 3])]).unwrap())
            .is_empty()
    );
    assert_state_data(&table, &state, 3, -1, "pkcs_padding", "true");

    assert_eq!(
        bytes(dispatch(&table, "crypto_final", std::slice::from_ref(&state)).unwrap()),
        [
            193, 179, 146, 124, 103, 81, 44, 50, 226, 217, 71, 231, 140, 211, 210, 41
        ]
    );
    assert_state_data(&table, &state, 3, 13, "pkcs_padding", "true");

    let decrypt = dispatch(
        &table,
        "crypto_init",
        &[
            atom("aes_128_cbc"),
            bin(KEY),
            bin(IV),
            list([
                option("encrypt", "false"),
                option("padding", "pkcs_padding"),
            ]),
        ],
    )
    .unwrap();
    assert_state_data(&table, &decrypt, 0, -1, "pkcs_padding", "false");
    assert!(
        bytes(
            dispatch(
                &table,
                "crypto_update",
                &[
                    decrypt.clone(),
                    bin(&[
                        193, 179, 146, 124, 103, 81, 44, 50, 226, 217, 71, 231, 140, 211, 210, 41,
                    ]),
                ],
            )
            .unwrap(),
        )
        .is_empty()
    );
    assert_eq!(
        bytes(dispatch(&table, "crypto_final", std::slice::from_ref(&decrypt)).unwrap()),
        [1, 2, 3]
    );
    // OpenSSL reports padding added during encryption. Decrypt states retain
    // the initial sentinel even after their padding is removed.
    assert_state_data(&table, &decrypt, 16, -1, "pkcs_padding", "false");

    let stream = dispatch(
        &table,
        "crypto_init",
        &[atom("aes_128_ctr"), bin(KEY), bin(IV), atom("true")],
    )
    .unwrap();
    dispatch(&table, "crypto_update", &[stream.clone(), bin(&[1, 2, 3])]).unwrap();
    assert_state_data(&table, &stream, 3, -1, "undefined", "true");
    dispatch(&table, "crypto_final", std::slice::from_ref(&stream)).unwrap();
    assert_state_data(&table, &stream, 3, 0, "undefined", "true");
}

#[test]
fn repeated_pkcs_final_continues_the_cipher_context() {
    let table = BifTable::new();
    let state = init(&table, "pkcs_padding");
    dispatch(&table, "crypto_update", &[state.clone(), bin(&[1, 2, 3])]).unwrap();

    dispatch(&table, "crypto_final", std::slice::from_ref(&state)).unwrap();
    assert_eq!(
        bytes(dispatch(&table, "crypto_final", std::slice::from_ref(&state)).unwrap()),
        [
            210, 110, 127, 181, 208, 241, 238, 168, 100, 86, 234, 113, 113, 111, 204, 191
        ]
    );
    assert_state_data(&table, &state, 3, 13, "pkcs_padding", "true");
}

#[test]
fn state_can_recover_after_an_unfilled_none_final() {
    let table = BifTable::new();
    let state = init(&table, "none");
    dispatch(&table, "crypto_update", &[state.clone(), bin(&[1, 2, 3])]).unwrap();

    assert_crypto_error(
        &table,
        "crypto_final",
        std::slice::from_ref(&state),
        crypto_error("error", 608, "Padding 'none' but unfilled last block"),
        None,
    );
    assert_state_data(&table, &state, 3, 13, "none", "true");

    assert_eq!(
        bytes(dispatch(&table, "crypto_update", &[state.clone(), bin(&[0; 13])]).unwrap()),
        [
            150, 60, 204, 246, 60, 150, 192, 245, 164, 145, 122, 239, 149, 70, 139, 183
        ]
    );
    assert!(
        bytes(dispatch(&table, "crypto_final", std::slice::from_ref(&state)).unwrap()).is_empty()
    );
    assert_state_data(&table, &state, 16, 0, "none", "true");
}

#[test]
fn repeated_final_preserves_padding_specific_lifecycle() {
    let table = BifTable::new();

    for padding in ["zero", "random"] {
        let state = init(&table, padding);
        dispatch(&table, "crypto_update", &[state.clone(), bin(&[1, 2, 3])]).unwrap();
        assert_eq!(
            bytes(dispatch(&table, "crypto_final", std::slice::from_ref(&state)).unwrap()).len(),
            16
        );
        assert_crypto_error(
            &table,
            "crypto_final",
            std::slice::from_ref(&state),
            crypto_error("error", 612, "Padding failed"),
            None,
        );
        assert_state_data(&table, &state, 3, 13, padding, "true");
    }

    let decrypt = dispatch(
        &table,
        "crypto_init",
        &[
            atom("aes_128_cbc"),
            bin(KEY),
            bin(IV),
            list([
                option("encrypt", "false"),
                option("padding", "pkcs_padding"),
            ]),
        ],
    )
    .unwrap();
    dispatch(
        &table,
        "crypto_update",
        &[
            decrypt.clone(),
            bin(&[
                193, 179, 146, 124, 103, 81, 44, 50, 226, 217, 71, 231, 140, 211, 210, 41,
            ]),
        ],
    )
    .unwrap();
    assert_eq!(
        bytes(dispatch(&table, "crypto_final", std::slice::from_ref(&decrypt)).unwrap()),
        [1, 2, 3]
    );
    assert_crypto_error(
        &table,
        "crypto_final",
        std::slice::from_ref(&decrypt),
        crypto_error("error", 636, "Can't finalize"),
        None,
    );
}

#[test]
fn invalid_pkcs_final_releases_the_rejected_block_on_the_next_update() {
    let table = BifTable::new();
    let state = dispatch(
        &table,
        "crypto_init",
        &[
            atom("aes_128_cbc"),
            bin(KEY),
            bin(IV),
            list([
                option("encrypt", "false"),
                option("padding", "pkcs_padding"),
            ]),
        ],
    )
    .unwrap();

    assert!(
        bytes(dispatch(&table, "crypto_update", &[state.clone(), bin(&[0; 16])]).unwrap())
            .is_empty()
    );
    assert_crypto_error(
        &table,
        "crypto_final",
        std::slice::from_ref(&state),
        crypto_error("error", 636, "Can't finalize"),
        None,
    );

    // OpenSSL's failed final mutates and retains the rejected block. Its next
    // update releases that post-error buffer before holding new partial input.
    assert_eq!(
        bytes(dispatch(&table, "crypto_update", &[state.clone(), bin(&[0; 8])]).unwrap()),
        [
            175, 101, 187, 71, 2, 105, 236, 215, 175, 1, 246, 143, 26, 43, 123, 120,
        ]
    );
    assert!(
        bytes(dispatch(&table, "crypto_update", &[state.clone(), bin(&[0; 8])]).unwrap())
            .is_empty()
    );
    assert_crypto_error(
        &table,
        "crypto_final",
        std::slice::from_ref(&state),
        crypto_error("error", 636, "Can't finalize"),
        None,
    );
    assert_eq!(
        bytes(dispatch(&table, "crypto_update", &[state, bin(&[0; 8])]).unwrap()),
        [
            20, 15, 15, 16, 17, 181, 34, 61, 121, 88, 119, 23, 255, 217, 236, 58,
        ]
    );
}

#[test]
fn stateful_failures_carry_otp_error_info_argument_numbers() {
    let table = BifTable::new();

    assert_crypto_error(
        &table,
        "crypto_get_data",
        &[atom("not_a_state")],
        crypto_error("badarg", 882, "Bad State"),
        Some(1),
    );
    let hash_state = dispatch(&table, "hash_init", &[atom("sha256")]).unwrap();
    assert_crypto_error(
        &table,
        "crypto_get_data",
        &[hash_state],
        crypto_error("badarg", 882, "Bad State"),
        Some(1),
    );
    assert_crypto_error(
        &table,
        "crypto_update",
        &[atom("not_a_state"), bin(&[])],
        crypto_error("badarg", 729, "Bad State"),
        Some(1),
    );
    assert_crypto_error(
        &table,
        "crypto_update",
        &[atom("not_a_state"), atom("not_iodata")],
        crypto_error("badarg", 745, "expected binary"),
        Some(2),
    );
    assert_crypto_error(
        &table,
        "crypto_final",
        &[atom("not_a_state")],
        crypto_error("badarg", 771, "Bad State"),
        Some(1),
    );

    assert_crypto_init_3_error(
        &table,
        [atom("aes_128_ecb"), bin(KEY), atom("not_options")],
        crypto_error("badarg", 122, "Options are not a boolean or a proper list"),
        Some(3),
    );
    assert_crypto_error(
        &table,
        "crypto_init",
        &[atom("aes_128_cbc"), bin(KEY), bin(IV), atom("not_options")],
        crypto_error("badarg", 122, "Options are not a boolean or a proper list"),
        Some(4),
    );

    for (args, reason, argument) in [
        (
            vec![Term::int(7), bin(KEY), bin(IV), atom("true")],
            crypto_error("badarg", 707, "Expected cipher name atom"),
            Some(1),
        ),
        (
            vec![
                atom("aes_128_cbc"),
                atom("not_iodata"),
                bin(IV),
                atom("true"),
            ],
            crypto_error("badarg", 230, "Bad key"),
            Some(2),
        ),
        (
            vec![atom("unknown_cipher"), bin(KEY), bin(IV), atom("true")],
            crypto_error("badarg", 244, "Unknown cipher"),
            Some(1),
        ),
        (
            vec![atom("aes_128_cbc"), bin(&[0; 15]), bin(IV), atom("true")],
            crypto_error("badarg", 246, "Bad key size"),
            Some(2),
        ),
        (
            vec![atom("aes_128_gcm"), bin(KEY), bin(&[0; 12]), atom("true")],
            crypto_error("badarg", 252, "Missing arguments for this cipher"),
            Some(1),
        ),
        (
            vec![
                atom("aes_128_cbc"),
                bin(KEY),
                atom("not_iodata"),
                atom("true"),
            ],
            crypto_error("badarg", 303, "Bad iv type"),
            Some(3),
        ),
        (
            vec![atom("aes_128_cbc"), bin(KEY), bin(&[0; 15]), atom("true")],
            crypto_error("badarg", 309, "Bad iv size"),
            Some(3),
        ),
    ] {
        assert_crypto_error(&table, "crypto_init", &args, reason, argument);
    }

    // crypto_init/3 inserts an internal empty IV as NIF argument 3. OTP keeps
    // the C error but maps that internal position to no public Erlang argument.
    assert_crypto_init_3_error(
        &table,
        [atom("aes_128_cbc"), bin(KEY), atom("true")],
        crypto_error("badarg", 309, "Bad iv size"),
        None,
    );

    // The same /3 call still validates public options and key before the
    // internally inserted empty IV. These combined-invalid cases keep the
    // wrapper's argument remapping and the NIF's validation order together.
    assert_crypto_init_3_error(
        &table,
        [atom("aes_128_cbc"), atom("bad_key"), atom("bad_opts")],
        crypto_error("badarg", 122, "Options are not a boolean or a proper list"),
        Some(3),
    );
    assert_crypto_init_3_error(
        &table,
        [atom("aes_128_cbc"), atom("bad_key"), atom("true")],
        crypto_error("badarg", 230, "Bad key"),
        Some(2),
    );

    // Validation order is observable when several arguments are wrong. The
    // outer NIF checks a non-atom cipher first; atom-valued calls then validate
    // options, key, provider/key size, and IV in that order.
    for (args, reason, argument) in [
        (
            vec![
                Term::int(7),
                atom("bad_key"),
                atom("bad_iv"),
                atom("bad_opts"),
            ],
            crypto_error("badarg", 707, "Expected cipher name atom"),
            Some(1),
        ),
        (
            vec![
                atom("aes_128_cbc"),
                atom("bad_key"),
                atom("bad_iv"),
                atom("bad_opts"),
            ],
            crypto_error("badarg", 122, "Options are not a boolean or a proper list"),
            Some(4),
        ),
        (
            vec![
                atom("unknown_cipher"),
                atom("bad_key"),
                atom("bad_iv"),
                atom("true"),
            ],
            crypto_error("badarg", 230, "Bad key"),
            Some(2),
        ),
        (
            vec![
                atom("unknown_cipher"),
                bin(KEY),
                atom("bad_iv"),
                atom("true"),
            ],
            crypto_error("badarg", 244, "Unknown cipher"),
            Some(1),
        ),
        (
            vec![
                atom("aes_128_cbc"),
                bin(&[0; 15]),
                atom("bad_iv"),
                atom("true"),
            ],
            crypto_error("badarg", 246, "Bad key size"),
            Some(2),
        ),
    ] {
        assert_crypto_error(&table, "crypto_init", &args, reason, argument);
    }
}
