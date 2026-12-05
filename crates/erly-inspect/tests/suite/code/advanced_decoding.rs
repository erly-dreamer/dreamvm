use erly_etf::Term;
use erly_inspect::code::{
    AtomicLoadErrorReason, AtomicLoadOutcome, CodeError, DebugInfo, DocOutcome, ObjectCode,
    parse_atomic_load_reply, parse_clash_reply, parse_get_chunk_reply, parse_get_debug_info_reply,
    parse_get_doc_reply, parse_get_object_code_reply, parse_modified_modules_reply,
    parse_module_md5_reply,
};
use erly_symbols::Atom;

fn atom(value: &str) -> Term {
    Term::Atom(Atom::known(value))
}

fn list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

fn charlist(value: &str) -> Term {
    list(
        value
            .chars()
            .map(|character| Term::Integer(character as i32))
            .collect(),
    )
}

fn badrpc(reason: &str) -> Term {
    Term::Tuple(vec![atom("badrpc"), atom(reason)])
}

#[test]
fn object_code_hit_and_miss_decode() {
    let reply = Term::Tuple(vec![
        atom("lists"),
        Term::Binary(vec![1, 2, 3]),
        charlist("/otp/lists.beam"),
    ]);
    assert_eq!(
        parse_get_object_code_reply(reply).unwrap(),
        Some(ObjectCode {
            module: Atom::known("lists"),
            binary: vec![1, 2, 3],
            filename: "/otp/lists.beam".to_owned(),
        })
    );
    assert_eq!(parse_get_object_code_reply(atom("error")).unwrap(), None);
}

#[test]
fn object_code_rejects_bad_fields_and_badrpc() {
    let wrong_binary = Term::Tuple(vec![atom("lists"), atom("binary"), charlist("x")]);
    assert!(matches!(
        parse_get_object_code_reply(wrong_binary),
        Err(CodeError::WrongValueType { key: "binary", .. })
    ));
    assert!(matches!(
        parse_get_object_code_reply(badrpc("nodedown")),
        Err(CodeError::BadRpc {
            call: "code:get_object_code",
            ..
        })
    ));
}

#[test]
fn object_code_badrpc_moves_reason_from_owned_reply() {
    let payload = vec![5, 6, 7, 8];
    let payload_ptr = payload.as_ptr();
    let reason = Term::Tuple(vec![atom("EXIT"), Term::Binary(payload)]);
    let reply = Term::Tuple(vec![atom("badrpc"), reason]);

    let Err(CodeError::BadRpc { reason, .. }) = parse_get_object_code_reply(reply) else {
        panic!("expected BadRpc");
    };
    let Term::Tuple(fields) = reason.as_ref() else {
        panic!("expected EXIT tuple");
    };
    let Term::Binary(payload) = &fields[1] else {
        panic!("expected binary reason payload");
    };

    assert_eq!(payload.as_ptr(), payload_ptr);
}

#[test]
fn atomic_load_decodes_every_documented_failure_reason() {
    let reasons = [
        ("badfile", AtomicLoadErrorReason::BadFile),
        ("nofile", AtomicLoadErrorReason::NoFile),
        (
            "on_load_not_allowed",
            AtomicLoadErrorReason::OnLoadNotAllowed,
        ),
        ("duplicated", AtomicLoadErrorReason::Duplicated),
        ("not_purged", AtomicLoadErrorReason::NotPurged),
        ("sticky_directory", AtomicLoadErrorReason::StickyDirectory),
        ("pending_on_load", AtomicLoadErrorReason::PendingOnLoad),
    ];
    let failures = reasons
        .iter()
        .map(|(reason, _)| Term::Tuple(vec![atom("sample"), atom(reason)]))
        .collect();
    let reply = Term::Tuple(vec![atom("error"), list(failures)]);
    let AtomicLoadOutcome::Failed(decoded) = parse_atomic_load_reply(reply).unwrap() else {
        panic!("expected failures");
    };
    assert_eq!(
        decoded
            .into_iter()
            .map(|(_, reason)| reason)
            .collect::<Vec<_>>(),
        reasons
            .into_iter()
            .map(|(_, reason)| reason)
            .collect::<Vec<_>>()
    );
    assert_eq!(
        parse_atomic_load_reply(atom("ok")).unwrap(),
        AtomicLoadOutcome::Loaded
    );
}

#[test]
fn atomic_load_rejects_unknown_reason_element_shape_and_badrpc() {
    let unknown = Term::Tuple(vec![
        atom("error"),
        list(vec![Term::Tuple(vec![atom("sample"), atom("future")])]),
    ]);
    assert!(matches!(
        parse_atomic_load_reply(unknown),
        Err(CodeError::UnknownAtomValue { .. })
    ));
    let malformed = Term::Tuple(vec![atom("error"), list(vec![atom("sample")])]);
    assert!(matches!(
        parse_atomic_load_reply(malformed),
        Err(CodeError::WrongElementType { .. })
    ));
    assert!(matches!(
        parse_atomic_load_reply(badrpc("nodedown")),
        Err(CodeError::BadRpc { .. })
    ));
}

#[test]
fn get_doc_preserves_payload_and_reason_atom() {
    let payload = Term::Tuple(vec![atom("docs_v1"), atom("sample")]);
    assert_eq!(
        parse_get_doc_reply(
            Term::Tuple(vec![atom("ok"), payload.clone()]),
            "code:get_doc/1"
        )
        .unwrap(),
        DocOutcome::Found(payload)
    );
    assert_eq!(
        parse_get_doc_reply(
            Term::Tuple(vec![atom("error"), atom("non_existing")]),
            "code:get_doc/2"
        )
        .unwrap(),
        DocOutcome::Failed(Atom::known("non_existing"))
    );
}

#[test]
fn get_doc_rejects_non_atom_reason_bad_tag_and_badrpc() {
    assert!(matches!(
        parse_get_doc_reply(
            Term::Tuple(vec![atom("error"), Term::SmallInteger(1)]),
            "code:get_doc/1"
        ),
        Err(CodeError::WrongValueType { key: "reason", .. })
    ));
    assert!(matches!(
        parse_get_doc_reply(
            Term::Tuple(vec![atom("unknown"), atom("missing")]),
            "code:get_doc/1"
        ),
        Err(CodeError::WrongValueType { key: "tag", .. })
    ));
    assert!(matches!(
        parse_get_doc_reply(badrpc("nodedown"), "code:get_doc/1"),
        Err(CodeError::BadRpc { .. })
    ));
}

#[test]
fn clash_and_modified_modules_decode_strictly() {
    assert_eq!(parse_clash_reply(atom("ok")).unwrap(), ());
    assert_eq!(
        parse_modified_modules_reply(list(vec![atom("one"), atom("two")])).unwrap(),
        vec![Atom::known("one"), Atom::known("two")]
    );
    assert!(matches!(
        parse_clash_reply(atom("true")),
        Err(CodeError::UnexpectedReply { .. })
    ));
    assert!(matches!(
        parse_modified_modules_reply(list(vec![Term::SmallInteger(1)])),
        Err(CodeError::WrongValueType { key: "module", .. })
    ));
}

#[test]
fn debug_info_distinguishes_none_lines_and_errors() {
    assert_eq!(
        parse_get_debug_info_reply(atom("none")).unwrap(),
        DebugInfo::None
    );
    let line = Term::Tuple(vec![Term::SmallInteger(7), Term::Map(Vec::new())]);
    // OTP debug-line maps carry `frame_size`, `vars`, and `calls` keys
    // (pinned OTP 29.1.2 `lib/kernel/src/code.erl` `debug_info()`).
    let annotated_line = Term::Tuple(vec![
        Term::SmallInteger(9),
        Term::Map(vec![
            (atom("frame_size"), Term::SmallInteger(8)),
            (
                atom("vars"),
                list(vec![Term::Tuple(vec![
                    Term::SmallInteger(1),
                    Term::Tuple(vec![atom("x"), Term::SmallInteger(0)]),
                ])]),
            ),
            (
                atom("calls"),
                list(vec![Term::Tuple(vec![
                    atom("erlang"),
                    atom("hd"),
                    Term::SmallInteger(1),
                ])]),
            ),
        ]),
    ]);
    assert_eq!(
        parse_get_debug_info_reply(list(vec![line.clone(), annotated_line.clone()])).unwrap(),
        DebugInfo::Lines(vec![line, annotated_line])
    );
    assert!(matches!(
        parse_get_debug_info_reply(atom("unexpected")),
        Err(CodeError::UnexpectedReply { .. })
    ));
    assert!(matches!(
        parse_get_debug_info_reply(badrpc("nodedown")),
        Err(CodeError::BadRpc { .. })
    ));
}

#[test]
fn md5_and_chunk_decode_binary_undefined_and_errors() {
    // Shared optional-binary contract: `undefined` maps to `None`, a
    // non-binary reply and a badrpc envelope are typed errors.
    for parser in [parse_module_md5_reply, parse_get_chunk_reply] {
        assert_eq!(parser(atom("undefined")).unwrap(), None);
        assert!(matches!(
            parser(atom("wrong")),
            Err(CodeError::UnexpectedReply { .. })
        ));
        assert!(matches!(
            parser(badrpc("badarg")),
            Err(CodeError::BadRpc { .. })
        ));
    }

    // `code:module_md5/1` returns the BEAM checksum field: fixed 16-byte
    // extent (`CHECKSUM_SIZE`), any other width is a typed error.
    let digest: Vec<u8> = (0..16).collect();
    assert_eq!(
        parse_module_md5_reply(Term::Binary(digest)).unwrap(),
        Some((0..16).collect::<Vec<u8>>())
    );
    assert!(matches!(
        parse_module_md5_reply(Term::Binary(vec![1, 2, 3])),
        Err(CodeError::WrongValueType { key: "md5", .. })
    ));

    // `code:get_chunk/2` extracts a named chunk: variable-size.
    assert_eq!(
        parse_get_chunk_reply(Term::Binary(vec![1, 2, 3])).unwrap(),
        Some(vec![1, 2, 3])
    );
}
