use std::sync::{Arc, Mutex};

use dreamvm_test_support::otp_harness::mock::{
    MockAdapter, atom_term, charlist, mock_peer_info, mock_rpc, ok_reply, proper_list,
};
use erly_dist::DistMessage;
use erly_etf::Term;

use erly_inspect::file::blocking::{
    FileClient, FileClientError, FileInfoOptions, FileTimeFormat, WriteFileOption,
};
use erly_inspect::file::{FileError, FileTime, FileType, PosixError};

fn build_live(replies: Vec<Term>) -> FileClient<MockAdapter> {
    build_live_with_sent(replies).0
}

fn build_live_with_sent(
    replies: Vec<Term>,
) -> (FileClient<MockAdapter>, Arc<Mutex<Vec<DistMessage>>>) {
    let (adapter, sent) = MockAdapter::new(replies);
    (
        FileClient::with_adapter(adapter, mock_rpc(), mock_peer_info()),
        sent,
    )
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

fn wire_charlist(value: &str) -> Term {
    proper_list(value.chars().map(|c| Term::Integer(c as i32)).collect())
}

fn build_failing_live() -> FileClient<MockAdapter> {
    let (adapter, _sent) = MockAdapter::failing();
    FileClient::with_adapter(adapter, mock_rpc(), mock_peer_info())
}

fn make_file_info_reply(size: i32, file_type: &str) -> Term {
    let time = Term::Tuple(vec![
        Term::Tuple(vec![
            Term::Integer(2024),
            Term::Integer(6),
            Term::Integer(1),
        ]),
        Term::Tuple(vec![Term::Integer(12), Term::Integer(0), Term::Integer(0)]),
    ]);
    ok_reply(Term::Tuple(vec![
        atom_term("file_info"),
        Term::Integer(size),
        atom_term(file_type),
        atom_term("read"),
        time.clone(),
        time.clone(),
        time,
        Term::Integer(0o644),
        Term::Integer(1),
        Term::Integer(8),
        Term::Integer(0),
        Term::Integer(12345),
        Term::Integer(1000),
        Term::Integer(1000),
    ]))
}

// ---------------------------------------------------------------------------
// Happy paths: read_file
// ---------------------------------------------------------------------------

#[test]
fn read_file_returns_binary_bytes() {
    let data = b"hello world\n".to_vec();
    let reply = ok_reply(Term::Binary(data.clone()));
    let mut live = build_live(vec![reply]);
    let result = live.read_file("/etc/hostname").expect("read_file");
    assert_eq!(result, data);
}

#[test]
fn read_file_empty_binary_returns_empty_vec() {
    let reply = ok_reply(Term::Binary(vec![]));
    let mut live = build_live(vec![reply]);
    let result = live.read_file("/tmp/empty").expect("read_file empty");
    assert!(result.is_empty());
}

// ---------------------------------------------------------------------------
// Happy paths: list_dir
// ---------------------------------------------------------------------------

#[test]
fn list_dir_empty_returns_empty_vec() {
    let reply = ok_reply(Term::Nil);
    let mut live = build_live(vec![reply]);
    let result = live.list_dir("/tmp/empty_dir").expect("list_dir empty");
    assert!(result.is_empty());
}

#[test]
fn list_dir_returns_decoded_filenames() {
    let reply = ok_reply(proper_list(vec![
        charlist("etc"),
        charlist("usr"),
        charlist("var"),
    ]));
    let mut live = build_live(vec![reply]);
    let result = live.list_dir("/").expect("list_dir /");
    assert_eq!(result, vec!["etc", "usr", "var"]);
}

// ---------------------------------------------------------------------------
// Happy paths: read_file_info
// ---------------------------------------------------------------------------

#[test]
fn read_file_info_returns_typed_info() {
    let reply = make_file_info_reply(1024, "regular");
    let mut live = build_live(vec![reply]);
    let info = live
        .read_file_info("/etc/hostname")
        .expect("read_file_info");
    assert_eq!(info.size, Some(1024));
    assert_eq!(info.file_type, Some(FileType::Regular));
}

#[test]
fn read_file_info_directory_type() {
    let reply = make_file_info_reply(4096, "directory");
    let mut live = build_live(vec![reply]);
    let info = live.read_file_info("/etc").expect("read_file_info dir");
    assert_eq!(info.file_type, Some(FileType::Directory));
}

// ---------------------------------------------------------------------------
// read_file_info_with_opts -- FileTimeFormat::Posix path
// ---------------------------------------------------------------------------

/// When the mock returns a file_info reply with posix-integer time fields,
/// `read_file_info_with_opts(..., FileTimeFormat::Posix)` surfaces them as
/// `FileTime::Posix { seconds }`.
#[test]
fn read_file_info_with_opts_posix_time_surfaces_posix_variant() {
    let epoch_seconds: i32 = 1_700_000_000;
    let posix_time = Term::Integer(epoch_seconds);
    let reply = ok_reply(Term::Tuple(vec![
        atom_term("file_info"),
        Term::Integer(512),
        atom_term("regular"),
        atom_term("read"),
        posix_time.clone(),
        posix_time.clone(),
        posix_time,
        Term::Integer(0o644),
        Term::Integer(1),
        Term::Integer(8),
        Term::Integer(0),
        Term::Integer(12345),
        Term::Integer(1000),
        Term::Integer(1000),
    ]));
    let (mut live, sent) = build_live_with_sent(vec![reply]);
    let info = live
        .read_file_info_with_opts("/etc/hostname", FileTimeFormat::Posix)
        .expect("posix time info");
    {
        let messages = sent.lock().unwrap();
        assert_eq!(messages.len(), 1);
        let (m, f, args) = extract_call(&messages[0]);
        assert_eq!((m, f), ("file", "read_file_info"));
        let expected_opts = proper_list(vec![Term::Tuple(vec![
            atom_term("time"),
            atom_term("posix"),
        ])]);
        assert_eq!(
            args,
            &proper_list(vec![wire_charlist("/etc/hostname"), expected_opts])
        );
    }
    match info.atime {
        Some(FileTime::Posix { seconds }) => {
            assert_eq!(seconds, i64::from(epoch_seconds));
        }
        other => panic!("expected Posix variant, got {other:?}"),
    }
    // mtime and ctime also carry posix timestamps.
    assert!(
        matches!(info.mtime, Some(FileTime::Posix { .. })),
        "mtime should be Posix, got {:?}",
        info.mtime
    );
    assert!(
        matches!(info.ctime, Some(FileTime::Posix { .. })),
        "ctime should be Posix, got {:?}",
        info.ctime
    );
}

// ---------------------------------------------------------------------------
// Enoent paths -- codec error surface
// ---------------------------------------------------------------------------

/// `read_file` with `{error, enoent}` surfaces as `Codec(Posix(Enoent))`.
#[test]
fn read_file_enoent_surfaces_as_codec_posix() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("enoent")]);
    let mut live = build_live(vec![reply]);
    let err = live.read_file("/nonexistent/xyzzy").unwrap_err();
    match err {
        FileClientError::Codec(FileError::Posix { reason, .. }) => {
            assert_eq!(reason, PosixError::Enoent);
        }
        other => panic!("expected Codec(Posix(Enoent)), got {other:?}"),
    }
}

/// `list_dir` with `{error, enoent}` surfaces as `Codec(Posix(Enoent))`.
#[test]
fn list_dir_enoent_surfaces_as_codec_posix() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("enoent")]);
    let mut live = build_live(vec![reply]);
    let err = live.list_dir("/nonexistent").unwrap_err();
    match err {
        FileClientError::Codec(FileError::Posix { reason, .. }) => {
            assert_eq!(reason, PosixError::Enoent);
        }
        other => panic!("expected Codec(Posix(Enoent)), got {other:?}"),
    }
}

/// `read_file_info` with `{error, enoent}` surfaces as `Codec(Posix(Enoent))`.
#[test]
fn read_file_info_enoent_surfaces_as_codec_posix() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("enoent")]);
    let mut live = build_live(vec![reply]);
    let err = live.read_file_info("/nonexistent").unwrap_err();
    match err {
        FileClientError::Codec(FileError::Posix { reason, .. }) => {
            assert_eq!(reason, PosixError::Enoent);
        }
        other => panic!("expected Codec(Posix(Enoent)), got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// FileTooLarge path
// ---------------------------------------------------------------------------

/// `read_file` with a binary that exceeds the default cap surfaces as
/// `Codec(FileTooLarge)`.
#[test]
fn read_file_too_large_surfaces_as_codec_variant() {
    // Build a binary slightly above the 16 MiB default cap.
    let big_data = vec![0u8; 16 * 1024 * 1024 + 1];
    let reply = ok_reply(Term::Binary(big_data.clone()));
    let mut live = build_live(vec![reply]);
    let err = live.read_file("/tmp/bigfile").unwrap_err();
    match err {
        FileClientError::Codec(FileError::FileTooLarge { size, cap, .. }) => {
            assert_eq!(size, big_data.len());
            assert_eq!(cap, 16 * 1024 * 1024);
        }
        other => panic!("expected Codec(FileTooLarge), got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Malformed reply path
// ---------------------------------------------------------------------------

/// A non-tuple reply surfaces as `Codec(UnexpectedReply)`.
#[test]
fn non_tuple_reply_is_codec_error() {
    let reply = atom_term("badrpc");
    let mut live = build_live(vec![reply]);
    let err = live.read_file("/etc/hostname").unwrap_err();
    assert!(
        matches!(err, FileClientError::Codec(_)),
        "expected Codec error, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// {badrpc, Reason} routing through the drive loop
//
// OTP's rpc:call/4 wraps remote crashes and nodedown in {badrpc, Reason}
// (rpc.erl::execute_call/3 lines 306-323). A regression in is_badrpc or
// in run_rpc reply routing would silently swallow the typed reason.
// These tests construct the actual 2-tuple and route it through each
// FileClient method to confirm FileError::BadRpc is lifted end-to-end.
// ---------------------------------------------------------------------------

fn badrpc_reply(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

/// `{badrpc, nodedown}` through `read_file` surfaces as top-level `BadRpc`.
/// The reason term (`nodedown` atom) is preserved in the BadRpc payload.
#[test]
fn read_file_badrpc_surfaces_typed_error() {
    let reply = badrpc_reply(atom_term("nodedown"));
    let mut live = build_live(vec![reply]);
    let err = live.read_file("/etc/hostname").unwrap_err();
    let FileClientError::BadRpc { call, reason } = err else {
        panic!("expected BadRpc, got {err:?}");
    };
    assert_eq!(call, "file:read_file/1");
    assert!(
        matches!(*reason, Term::Atom(ref a) if a.as_str() == "nodedown"),
        "reason should be atom `nodedown`, got {reason:?}"
    );
}

/// `{badrpc, nodedown}` through `list_dir` surfaces as top-level `BadRpc`.
#[test]
fn list_dir_badrpc_surfaces_typed_error() {
    let reply = badrpc_reply(atom_term("nodedown"));
    let mut live = build_live(vec![reply]);
    let err = live.list_dir("/").unwrap_err();
    let FileClientError::BadRpc { call, reason } = err else {
        panic!("expected BadRpc, got {err:?}");
    };
    assert_eq!(call, "file:list_dir/1");
    assert!(
        matches!(*reason, Term::Atom(ref a) if a.as_str() == "nodedown"),
        "reason should be atom `nodedown`, got {reason:?}"
    );
}

/// `{badrpc, nodedown}` through `read_file_info` surfaces as top-level
/// `BadRpc`.
#[test]
fn read_file_info_badrpc_surfaces_typed_error() {
    let reply = badrpc_reply(atom_term("nodedown"));
    let mut live = build_live(vec![reply]);
    let err = live.read_file_info("/etc/hostname").unwrap_err();
    let FileClientError::BadRpc { call, reason } = err else {
        panic!("expected BadRpc, got {err:?}");
    };
    assert_eq!(call, "file:read_file_info/1");
    assert!(
        matches!(*reason, Term::Atom(ref a) if a.as_str() == "nodedown"),
        "reason should be atom `nodedown`, got {reason:?}"
    );
}

// ---------------------------------------------------------------------------
// {error, {no_translation, Binary}} routing through the drive loop
//
// OTP's file:list_dir/1 returns {error, {no_translation, Filename}} when a
// directory entry's bytes cannot be translated into the VM's filename encoding
// (kernel/src/file.erl:1034-1042, +fnue mode). The raw latin-1 filename bytes
// must be preserved in FileError::NoTranslation -- not stringified, not
// dropped. This test routes the full {error, {no_translation, Binary}} shape
// through FileClient::list_dir to confirm end-to-end surfacing.
// ---------------------------------------------------------------------------

/// `{error, {no_translation, Binary}}` through `list_dir` surfaces as
/// `Codec(NoTranslation)` with the raw bytes preserved.
#[test]
fn list_dir_no_translation_surfaces_typed_error() {
    let raw_bytes = vec![0xFFu8, 0xFE, 0xFD];
    let reply = Term::Tuple(vec![
        atom_term("error"),
        Term::Tuple(vec![
            atom_term("no_translation"),
            Term::Binary(raw_bytes.clone()),
        ]),
    ]);
    let mut live = build_live(vec![reply]);
    let err = live.list_dir("/mnt/nasty").unwrap_err();
    let FileClientError::Codec(FileError::NoTranslation { call, filename }) = err else {
        panic!("expected Codec(NoTranslation), got {err:?}");
    };
    assert_eq!(call, "file:list_dir/1");
    assert_eq!(
        filename, raw_bytes,
        "raw filename bytes must be preserved verbatim"
    );
}

// ---------------------------------------------------------------------------
// Live-only failure paths
// ---------------------------------------------------------------------------

/// Adapter `send` failure surfaces as `Adapter`.
#[test]
fn adapter_send_error_surfaces_as_adapter_variant() {
    let mut live = build_failing_live();
    let err = live.read_file("/etc/hostname").unwrap_err();
    assert!(
        matches!(err, FileClientError::Adapter(_)),
        "expected Adapter error, got {err:?}"
    );
}

/// `RpcTimeout` surfaces when no reply arrives. A short per-call timeout
/// (via `set_rpc_timeout`) keeps this fast so it runs by default rather
/// than waiting the 5s production default.
#[test]
fn rpc_timeout_surfaces_on_no_reply() {
    let mut live = build_live(vec![]);
    live.set_rpc_timeout(std::time::Duration::from_millis(50));
    let err = live.read_file("/etc/hostname").unwrap_err();
    assert!(
        matches!(err, FileClientError::RpcTimeout { .. }),
        "expected RpcTimeout, got {err:?}"
    );
}

/// `NodeDown` variant displays the call name.
#[test]
fn node_down_error_displays_call_name() {
    let err = FileClientError::NodeDown {
        call: "file:read_file/1",
    };
    let msg = err.to_string();
    assert!(
        msg.contains("file:read_file/1"),
        "NodeDown should display the call name: {msg}"
    );
}

#[test]
fn mutation_methods_accept_ok_replies_in_order() {
    let replies = vec![atom_term("ok"); 11];
    let (mut live, sent) = build_live_with_sent(replies);
    live.write_file("/tmp/a", b"a").unwrap();
    live.write_file_with_options("/tmp/a", b"b", &[WriteFileOption::Append])
        .unwrap();
    live.rename("/tmp/a", "/tmp/b").unwrap();
    live.make_dir("/tmp/d").unwrap();
    live.change_mode("/tmp/b", 0o600).unwrap();
    live.change_owner("/tmp/b", 1000).unwrap();
    live.change_time(
        "/tmp/b",
        erly_inspect::file::blocking::FileDateTime::new(2026, 7, 30, 12, 0, 0),
    )
    .unwrap();
    live.make_link("/tmp/b", "/tmp/hard").unwrap();
    live.make_symlink("/tmp/b", "/tmp/sym").unwrap();
    live.delete("/tmp/b").unwrap();
    live.del_dir("/tmp/d").unwrap();

    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 11);
    let actual: Vec<(&str, &str, &Term)> = messages.iter().map(extract_call).collect();
    let expected = [
        (
            "file",
            "write_file",
            proper_list(vec![wire_charlist("/tmp/a"), Term::Binary(b"a".to_vec())]),
        ),
        (
            "file",
            "write_file",
            proper_list(vec![
                wire_charlist("/tmp/a"),
                Term::Binary(b"b".to_vec()),
                proper_list(vec![atom_term("append")]),
            ]),
        ),
        (
            "file",
            "rename",
            proper_list(vec![wire_charlist("/tmp/a"), wire_charlist("/tmp/b")]),
        ),
        (
            "file",
            "make_dir",
            proper_list(vec![wire_charlist("/tmp/d")]),
        ),
        (
            "file",
            "change_mode",
            proper_list(vec![wire_charlist("/tmp/b"), Term::Integer(0o600)]),
        ),
        (
            "file",
            "change_owner",
            proper_list(vec![wire_charlist("/tmp/b"), Term::Integer(1000)]),
        ),
        (
            "file",
            "change_time",
            proper_list(vec![
                wire_charlist("/tmp/b"),
                Term::Tuple(vec![
                    Term::Tuple(vec![
                        Term::Integer(2026),
                        Term::Integer(7),
                        Term::Integer(30),
                    ]),
                    Term::Tuple(vec![Term::Integer(12), Term::Integer(0), Term::Integer(0)]),
                ]),
            ]),
        ),
        (
            "file",
            "make_link",
            proper_list(vec![wire_charlist("/tmp/b"), wire_charlist("/tmp/hard")]),
        ),
        (
            "file",
            "make_symlink",
            proper_list(vec![wire_charlist("/tmp/b"), wire_charlist("/tmp/sym")]),
        ),
        ("file", "delete", proper_list(vec![wire_charlist("/tmp/b")])),
        (
            "file",
            "del_dir",
            proper_list(vec![wire_charlist("/tmp/d")]),
        ),
    ];
    for ((am, af, aa), (em, ef, ea)) in actual.iter().zip(expected.iter()) {
        assert_eq!((*am, *af), (*em, *ef));
        assert_eq!(*aa, ea);
    }
}

#[test]
fn mutation_error_preserves_operation_label() {
    let reply = Term::Tuple(vec![atom_term("error"), atom_term("eexist")]);
    let mut live = build_live(vec![reply]);
    let error = live.make_symlink("/tmp/a", "/tmp/b").unwrap_err();
    assert!(matches!(
        error,
        FileClientError::Codec(FileError::Posix {
            call: "file:make_symlink/2",
            reason: PosixError::Eexist,
        })
    ));
}

#[test]
fn link_queries_decode_target_and_symlink_metadata() {
    let (mut live, sent) = build_live_with_sent(vec![
        ok_reply(charlist("../target")),
        make_file_info_reply(9, "symlink"),
        make_file_info_reply(9, "symlink"),
    ]);
    assert_eq!(live.read_link("/tmp/sym").unwrap(), "../target");
    assert_eq!(
        live.read_link_info("/tmp/sym").unwrap().file_type,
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
        .unwrap()
        .file_type,
        Some(FileType::Symlink)
    );

    let messages = sent.lock().unwrap();
    assert_eq!(messages.len(), 3);
    let (m0, f0, a0) = extract_call(&messages[0]);
    assert_eq!((m0, f0), ("file", "read_link"));
    assert_eq!(a0, &proper_list(vec![wire_charlist("/tmp/sym")]));

    let (m1, f1, a1) = extract_call(&messages[1]);
    assert_eq!((m1, f1), ("file", "read_link_info"));
    assert_eq!(a1, &proper_list(vec![wire_charlist("/tmp/sym")]));

    let (m2, f2, a2) = extract_call(&messages[2]);
    assert_eq!((m2, f2), ("file", "read_link_info"));
    let expected_opts = proper_list(vec![
        Term::Tuple(vec![atom_term("time"), atom_term("local")]),
        atom_term("raw"),
    ]);
    assert_eq!(
        a2,
        &proper_list(vec![wire_charlist("/tmp/sym"), expected_opts])
    );
}

/// A reply in the other time representation is not the answer to the
/// request: OTP honors `{time, posix}` with epoch seconds and
/// `{time, local}`/`{time, universal}` with calendar tuples, so the
/// option-aware wrappers reject a mismatched shape instead of returning
/// times in the wrong representation.
#[test]
fn read_file_info_with_options_rejects_time_format_mismatch() {
    // Calendar reply, Posix requested.
    let mut live = build_live(vec![make_file_info_reply(1024, "regular")]);
    let err = live
        .read_file_info_with_options(
            "/etc/hostname",
            FileInfoOptions {
                time_format: FileTimeFormat::Posix,
                raw: false,
            },
        )
        .expect_err("calendar reply to a posix request must be rejected");
    assert!(
        matches!(
            err,
            FileClientError::Codec(FileError::WrongFieldType { .. })
        ),
        "expected WrongFieldType for the calendar reply, got {err:?}"
    );

    // Posix reply, Local requested.
    let posix_time = Term::Integer(1_700_000_000);
    let posix_reply = make_file_info_reply_with_time(1024, "regular", posix_time);
    let mut live = build_live(vec![posix_reply]);
    let err = live
        .read_file_info_with_options(
            "/etc/hostname",
            FileInfoOptions {
                time_format: FileTimeFormat::Local,
                raw: false,
            },
        )
        .expect_err("posix reply to a local request must be rejected");
    assert!(
        matches!(
            err,
            FileClientError::Codec(FileError::WrongFieldType { .. })
        ),
        "expected WrongFieldType for the posix reply, got {err:?}"
    );
}

/// The link-info variant shares the format check.
#[test]
fn read_link_info_with_options_rejects_time_format_mismatch() {
    let mut live = build_live(vec![make_file_info_reply(1, "symlink")]);
    let err = live
        .read_link_info_with_options(
            "/tmp/link",
            FileInfoOptions {
                time_format: FileTimeFormat::Posix,
                raw: false,
            },
        )
        .expect_err("calendar reply to a posix link-info request must be rejected");
    assert!(
        matches!(
            err,
            FileClientError::Codec(FileError::WrongFieldType { .. })
        ),
        "expected WrongFieldType, got {err:?}"
    );
}

/// A file_info tuple with an arbitrary time term in all three slots.
fn make_file_info_reply_with_time(size: i32, file_type: &str, time: Term) -> Term {
    ok_reply(Term::Tuple(vec![
        atom_term("file_info"),
        Term::Integer(size),
        atom_term(file_type),
        atom_term("read"),
        time.clone(),
        time.clone(),
        time,
        Term::Integer(0o644),
        Term::Integer(1),
        Term::Integer(8),
        Term::Integer(0),
        Term::Integer(12345),
        Term::Integer(1000),
        Term::Integer(1000),
    ]))
}
