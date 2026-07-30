//! Async client reply routing for the file capability family.

use erly_etf::Term;
use erly_file_tokio::{
    ClosedReason, FileDateTime, FileError, FileInfoOptions, FileTimeFormat, FileTokioClient,
    FileTokioClientError, FileType, PosixError, WriteFileOption,
};
use erly_otp_harness::mock_async::{MockAsyncAdapter, mock_peer_info, mock_rpc};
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
    let (adapter, _) = MockAsyncAdapter::new(replies);
    FileTokioClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

#[tokio::test]
async fn query_methods_decode_typed_results_and_options() {
    let live = client(vec![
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
}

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
