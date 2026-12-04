use std::sync::{Arc, Mutex};

use dreamvm_test_support::otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
use erly_dist::DistMessage;
use erly_etf::Term;
use erly_inspect::file::tokio::{
    ClosedReason, FileDateTime, FileError, FileInfoOptions, FileTimeFormat, FileTokioClient,
    FileTokioClientError, FileType, PosixError, WriteFileOption,
};
use erly_symbols::Atom;

fn atom(name: &str) -> Term {
    Term::Atom(Atom::known(name))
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

fn ok(payload: Term) -> Term {
    Term::Tuple(vec![atom("ok"), payload])
}

fn file_info(file_type: &str) -> Term {
    let time = Term::Tuple(vec![
        Term::Tuple(vec![
            Term::Integer(2026),
            Term::Integer(7),
            Term::Integer(30),
        ]),
        Term::Tuple(vec![Term::Integer(12), Term::Integer(0), Term::Integer(0)]),
    ]);
    ok(Term::Tuple(vec![
        atom("file_info"),
        Term::Integer(3),
        atom(file_type),
        atom("read_write"),
        time.clone(),
        time.clone(),
        time,
        Term::Integer(0o640),
        Term::Integer(1),
        Term::Integer(1),
        Term::Integer(0),
        Term::Integer(2),
        Term::Integer(1000),
        Term::Integer(1000),
    ]))
}

fn client(replies: Vec<Term>) -> FileTokioClient<MockAsyncAdapter> {
    client_with_sent(replies).0
}

fn client_with_sent(
    replies: Vec<Term>,
) -> (
    FileTokioClient<MockAsyncAdapter>,
    Arc<Mutex<Vec<DistMessage>>>,
) {
    let (adapter, sent) = MockAsyncAdapter::new(replies);
    (
        FileTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info()),
        sent,
    )
}

fn wire_charlist(value: &str) -> Term {
    list(value.chars().map(|c| Term::Integer(c as i32)).collect())
}

fn extract_call(msg: &DistMessage) -> (&str, &str, &Term) {
    let DistMessage::RegSend {
        to_name, message, ..
    } = msg
    else {
        panic!("expected RegSend, got {msg:?}");
    };
    assert_eq!(to_name.as_str(), "rex", "RegSend should target rex");
    let Term::Tuple(envelope) = message else {
        panic!("expected envelope tuple");
    };
    assert_eq!(envelope.len(), 3);
    let Term::Tuple(request) = &envelope[2] else {
        panic!("request is a tuple");
    };
    assert!(request.len() >= 4);
    let Term::Atom(m) = &request[1] else {
        panic!("M is atom");
    };
    let Term::Atom(f) = &request[2] else {
        panic!("F is atom");
    };
    (m.as_str(), f.as_str(), &request[3])
}

#[tokio::test]
async fn query_methods_decode_typed_results_and_options() {
    let (live, sent) = client_with_sent(vec![
        ok(Term::Binary(b"abc".to_vec())),
        ok(list(vec![charlist("a"), charlist("b")])),
        file_info("regular"),
        ok(charlist("../target")),
        file_info("symlink"),
        file_info("symlink"),
    ]);
    assert_eq!(live.read_file("/tmp/a").await.unwrap(), b"abc");
    assert_eq!(live.list_dir("/tmp").await.unwrap(), ["a", "b"]);
    assert_eq!(
        live.read_file_info("/tmp/a").await.unwrap().file_type,
        Some(FileType::Regular)
    );
    assert_eq!(live.read_link("/tmp/sym").await.unwrap(), "../target");
    assert_eq!(
        live.read_link_info("/tmp/sym").await.unwrap().file_type,
        Some(FileType::Symlink)
    );
    assert_eq!(
        live.read_link_info_with_options(
            "/tmp/sym",
            FileInfoOptions {
                time_format: FileTimeFormat::Local,
                raw: true,
            },
        )
        .await
        .unwrap()
        .file_type,
        Some(FileType::Symlink)
    );

    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 6);
    let expected = [
        ("file", "read_file", list(vec![wire_charlist("/tmp/a")])),
        ("file", "list_dir", list(vec![wire_charlist("/tmp")])),
        (
            "file",
            "read_file_info",
            list(vec![wire_charlist("/tmp/a")]),
        ),
        ("file", "read_link", list(vec![wire_charlist("/tmp/sym")])),
        (
            "file",
            "read_link_info",
            list(vec![wire_charlist("/tmp/sym")]),
        ),
        (
            "file",
            "read_link_info",
            list(vec![
                wire_charlist("/tmp/sym"),
                list(vec![
                    Term::Tuple(vec![atom("time"), atom("local")]),
                    atom("raw"),
                ]),
            ]),
        ),
    ];
    for (msg, (em, ef, ea)) in messages.iter().zip(expected.iter()) {
        let (am, af, aa) = extract_call(msg);
        assert_eq!((am, af), (*em, *ef));
        assert_eq!(aa, ea);
    }
}

/// Acknowledgement-only smoke check for the async mutation methods (verifies each
/// method accepts `ok` without inspecting the outbound send trace; ordered send
/// traces for all 11 mutations are verified in `file_blocking`).
#[tokio::test]
async fn mutation_methods_accept_ok_replies() {
    let live = client(vec![atom("ok"); 11]);
    live.write_file("/tmp/a", b"a").await.unwrap();
    live.write_file_with_options("/tmp/a", b"b", &[WriteFileOption::Append])
        .await
        .unwrap();
    live.rename("/tmp/a", "/tmp/b").await.unwrap();
    live.make_dir("/tmp/d").await.unwrap();
    live.change_mode("/tmp/b", 0o600).await.unwrap();
    live.change_owner("/tmp/b", 1000).await.unwrap();
    live.change_time("/tmp/b", FileDateTime::new(2026, 7, 30, 12, 0, 0))
        .await
        .unwrap();
    live.make_link("/tmp/b", "/tmp/hard").await.unwrap();
    live.make_symlink("/tmp/b", "/tmp/sym").await.unwrap();
    live.delete("/tmp/b").await.unwrap();
    live.del_dir("/tmp/d").await.unwrap();
}

#[tokio::test]
async fn mutation_errors_and_badrpc_are_typed() {
    let live = client(vec![
        Term::Tuple(vec![atom("error"), atom("eexist")]),
        Term::Tuple(vec![atom("badrpc"), atom("nodedown")]),
    ]);
    let error = live.make_symlink("/a", "/b").await.unwrap_err();
    assert!(matches!(
        error,
        FileTokioClientError::Codec(FileError::Posix {
            call: "file:make_symlink/2",
            reason: PosixError::Eexist,
        })
    ));
    let error = live.delete("/a").await.unwrap_err();
    assert!(matches!(
        error,
        FileTokioClientError::BadRpc {
            call: "file:delete/1",
            ..
        }
    ));
}

#[tokio::test]
async fn adapter_failure_surfaces_node_down() {
    let (adapter, _) = MockAsyncAdapter::failing();
    let live = FileTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info());
    let error = live.read_file("/tmp/a").await.unwrap_err();
    assert!(matches!(error, FileTokioClientError::NodeDown { .. }));
}

#[test]
fn node_down_display_names_call() {
    let error = FileTokioClientError::NodeDown {
        call: "file:read_link/1",
        reason: ClosedReason::ConnectionClosed,
    };
    assert!(error.to_string().contains("file:read_link/1"));
}

/// A reply in the other time representation is not the answer to the
/// request: OTP honors `{time, posix}` with epoch seconds and
/// `{time, local}`/`{time, universal}` with calendar tuples, so the
/// option-aware wrappers reject a mismatched shape instead of returning
/// times in the wrong representation.
#[tokio::test]
async fn read_file_info_with_options_rejects_time_format_mismatch() {
    // Calendar reply, Posix requested.
    let (live, _sent) = client_with_sent(vec![file_info("regular")]);
    let err = live
        .read_file_info_with_options(
            "/etc/hostname",
            FileInfoOptions {
                time_format: FileTimeFormat::Posix,
                raw: false,
            },
        )
        .await
        .expect_err("calendar reply to a posix request must be rejected");
    assert!(
        matches!(
            err,
            FileTokioClientError::Codec(FileError::WrongFieldType { .. })
        ),
        "expected WrongFieldType for the calendar reply, got {err:?}"
    );

    // Posix reply, Local requested.
    let posix_time = Term::Integer(1_700_000_000);
    let posix_reply = ok(Term::Tuple(vec![
        atom("file_info"),
        Term::Integer(3),
        atom("regular"),
        atom("read_write"),
        posix_time.clone(),
        posix_time.clone(),
        posix_time,
        Term::Integer(0o640),
        Term::Integer(1),
        Term::Integer(1),
        Term::Integer(0),
        Term::Integer(2),
        Term::Integer(1000),
        Term::Integer(1000),
    ]));
    let (live, _sent) = client_with_sent(vec![posix_reply]);
    let err = live
        .read_file_info_with_options(
            "/etc/hostname",
            FileInfoOptions {
                time_format: FileTimeFormat::Local,
                raw: false,
            },
        )
        .await
        .expect_err("posix reply to a local request must be rejected");
    assert!(
        matches!(
            err,
            FileTokioClientError::Codec(FileError::WrongFieldType { .. })
        ),
        "expected WrongFieldType for the posix reply, got {err:?}"
    );
}

/// The link-info variant shares the format check.
#[tokio::test]
async fn read_link_info_with_options_rejects_time_format_mismatch() {
    let (live, _sent) = client_with_sent(vec![file_info("symlink")]);
    let err = live
        .read_link_info_with_options(
            "/tmp/link",
            FileInfoOptions {
                time_format: FileTimeFormat::Posix,
                raw: false,
            },
        )
        .await
        .expect_err("calendar reply to a posix link-info request must be rejected");
    assert!(
        matches!(
            err,
            FileTokioClientError::Codec(FileError::WrongFieldType { .. })
        ),
        "expected WrongFieldType, got {err:?}"
    );
}
