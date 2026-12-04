use dreamvm_test_support::otp_harness::mock::{atom_term, charlist, ok_reply, proper_list};
use erly_etf::{BigInt, Sign, Term};
use erly_inspect::file::{
    Access, FileError, FileInfo, FileTime, FileType, PosixError, parse_file_info_reply,
    parse_list_dir_reply, parse_mutation_reply, parse_read_file_info_reply, parse_read_file_reply,
    parse_read_link_reply,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn error_reply(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("error"), reason])
}

fn unexpected_tag_reply() -> Term {
    Term::Tuple(vec![atom_term("unexpected"), atom_term("payload")])
}

fn assert_unexpected<T>(result: Result<T, FileError>) {
    assert!(
        matches!(result, Err(FileError::UnexpectedReply { .. })),
        "expected UnexpectedReply"
    );
}

/// Encode a non-negative integer at its natural wire width: the declared
/// `u64` domain must survive, so values beyond `i32` go out as `BigInt`
/// rather than being truncated by a cast.
fn nonneg_integer_term(value: u64) -> Term {
    if value <= u8::MAX as u64 {
        Term::SmallInteger(value as u8)
    } else if value <= i32::MAX as u64 {
        Term::Integer(value as i32)
    } else {
        Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: value.to_le_bytes().to_vec(),
        })
    }
}

fn file_info_tuple(size: u64, file_type: &str, access: &str, year: u16) -> Term {
    // {file_info, Size, Type, Access, Atime, Mtime, Ctime, Mode, Links,
    //  MajorDevice, MinorDevice, Inode, Uid, Gid}
    let time = make_time_tuple(year, 1, 1, 0, 0, 0);
    Term::Tuple(vec![
        atom_term("file_info"),
        nonneg_integer_term(size),
        atom_term(file_type),
        atom_term(access),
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
    ])
}

fn make_time_tuple(y: u16, mo: u8, d: u8, h: u8, mi: u8, s: u8) -> Term {
    Term::Tuple(vec![
        Term::Tuple(vec![
            Term::Integer(y as i32),
            Term::Integer(mo as i32),
            Term::Integer(d as i32),
        ]),
        Term::Tuple(vec![
            Term::Integer(h as i32),
            Term::Integer(mi as i32),
            Term::Integer(s as i32),
        ]),
    ])
}

// ---------------------------------------------------------------------------
// parse_read_file_reply -- happy paths
// ---------------------------------------------------------------------------

#[test]
fn read_file_ok_returns_bytes() {
    let bytes = b"hello world".to_vec();
    let reply = ok_reply(Term::Binary(bytes.clone()));
    let result = parse_read_file_reply(reply, None).expect("ok binary");
    assert_eq!(result, bytes);
}

#[test]
fn read_file_ok_empty_binary_returns_empty_vec() {
    let reply = ok_reply(Term::Binary(vec![]));
    let result = parse_read_file_reply(reply, None).expect("ok empty binary");
    assert!(result.is_empty());
}

#[test]
fn read_file_max_bytes_within_cap_ok() {
    let bytes = vec![0u8; 100];
    let reply = ok_reply(Term::Binary(bytes.clone()));
    let result = parse_read_file_reply(reply, Some(200)).expect("within cap");
    assert_eq!(result.len(), 100);
}

// ---------------------------------------------------------------------------
// parse_read_file_reply -- FileTooLarge
// ---------------------------------------------------------------------------

#[test]
fn read_file_exceeds_max_bytes_returns_too_large() {
    let bytes = vec![0u8; 1000];
    let reply = ok_reply(Term::Binary(bytes));
    let err = parse_read_file_reply(reply, Some(500)).unwrap_err();
    match err {
        FileError::FileTooLarge { size, cap, .. } => {
            assert_eq!(size, 1000);
            assert_eq!(cap, 500);
        }
        other => panic!("expected FileTooLarge, got {other:?}"),
    }
}

#[test]
fn read_file_exactly_at_cap_ok() {
    let bytes = vec![0u8; 500];
    let reply = ok_reply(Term::Binary(bytes.clone()));
    // Exactly at cap should NOT trigger FileTooLarge.
    let result = parse_read_file_reply(reply, Some(500)).expect("at cap is ok");
    assert_eq!(result.len(), 500);
}

// ---------------------------------------------------------------------------
// parse_read_file_reply -- posix errors
// ---------------------------------------------------------------------------

#[test]
fn read_file_error_enoent() {
    let reply = error_reply(atom_term("enoent"));
    let err = parse_read_file_reply(reply, None).unwrap_err();
    match err {
        FileError::Posix { reason, .. } => assert_eq!(reason, PosixError::Enoent),
        other => panic!("expected Posix(Enoent), got {other:?}"),
    }
}

#[test]
fn read_file_error_eacces() {
    let reply = error_reply(atom_term("eacces"));
    let err = parse_read_file_reply(reply, None).unwrap_err();
    match err {
        FileError::Posix { reason, .. } => assert_eq!(reason, PosixError::Eacces),
        other => panic!("expected Posix(Eacces), got {other:?}"),
    }
}

#[test]
fn read_file_error_eisdir() {
    let reply = error_reply(atom_term("eisdir"));
    let err = parse_read_file_reply(reply, None).unwrap_err();
    match err {
        FileError::Posix { reason, .. } => assert_eq!(reason, PosixError::Eisdir),
        other => panic!("expected Posix(Eisdir), got {other:?}"),
    }
}

/// Unknown posix atom surfaces as `PosixError::Other`, not a fabricated variant.
#[test]
fn read_file_error_unknown_posix_atom_becomes_other() {
    let reply = error_reply(atom_term("enewfutureatom"));
    let err = parse_read_file_reply(reply, None).unwrap_err();
    match err {
        FileError::Posix { reason, .. } => {
            assert_eq!(reason, PosixError::Other("enewfutureatom".to_owned()));
        }
        other => panic!("expected Posix(Other), got {other:?}"),
    }
}

/// All documented posix atoms decode to their typed variant (coverage sweep).
#[test]
fn read_file_posix_atom_coverage() {
    let known_posix = [
        ("eacces", PosixError::Eacces),
        ("eagain", PosixError::Eagain),
        ("ebadf", PosixError::Ebadf),
        ("enoent", PosixError::Enoent),
        ("enospc", PosixError::Enospc),
        ("enotdir", PosixError::Enotdir),
        ("enxio", PosixError::Enxio),
        ("eisdir", PosixError::Eisdir),
        ("eloop", PosixError::Eloop),
        ("eperm", PosixError::Eperm),
        ("erofs", PosixError::Erofs),
        ("exdev", PosixError::Exdev),
    ];
    for (atom_str, expected) in &known_posix {
        let reply = error_reply(atom_term(atom_str));
        let err = parse_read_file_reply(reply, None).unwrap_err();
        match err {
            FileError::Posix { reason, .. } => {
                assert_eq!(
                    &reason, expected,
                    "atom '{atom_str}' should decode to {expected:?}"
                );
            }
            other => panic!("atom '{atom_str}': expected Posix, got {other:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// parse_read_file_reply -- shape mismatches
// ---------------------------------------------------------------------------

#[test]
fn read_file_non_tuple_reply_is_unexpected() {
    let err = parse_read_file_reply(atom_term("badrpc"), None).unwrap_err();
    assert!(
        matches!(err, FileError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn read_file_ok_non_binary_payload_is_expected_binary_error() {
    let reply = ok_reply(atom_term("not_a_binary"));
    let err = parse_read_file_reply(reply, None).unwrap_err();
    assert!(
        matches!(err, FileError::ExpectedBinary { .. }),
        "expected ExpectedBinary, got {err:?}"
    );
}

#[test]
fn read_file_error_non_atom_reason_is_unexpected() {
    let reply = error_reply(Term::Integer(42));
    let err = parse_read_file_reply(reply, None).unwrap_err();
    assert!(
        matches!(err, FileError::UnexpectedErrorReason { .. }),
        "expected UnexpectedErrorReason, got {err:?}"
    );
}

#[test]
fn reply_decoders_reject_non_otp_tuple_tags_without_panicking() {
    assert_unexpected(parse_read_file_reply(unexpected_tag_reply(), None));
    assert_unexpected(parse_list_dir_reply(unexpected_tag_reply()));
    assert_unexpected(parse_read_file_info_reply(unexpected_tag_reply()));
    assert_unexpected(parse_file_info_reply(
        unexpected_tag_reply(),
        "file:read_link_info/2",
    ));
    assert_unexpected(parse_read_link_reply(unexpected_tag_reply()));
    assert_unexpected(parse_mutation_reply(
        unexpected_tag_reply(),
        "file:rename/2",
    ));
}

// ---------------------------------------------------------------------------
// parse_read_file_reply -- badarg / terminated / system_limit routing
//
// OTP `file.erl:1073` specs the return type as
// `{error, posix() | badarg | terminated | system_limit}`.
// The three non-posix atoms are documented alternatives to the posix set
// and must route to their own typed variants, not to FileError::Posix.
// ---------------------------------------------------------------------------

/// `badarg` routes to `FileError::BadArg`, not `FileError::Posix`.
#[test]
fn decode_badarg_routes_to_bad_arg_variant() {
    let reply = error_reply(atom_term("badarg"));
    let err = parse_read_file_reply(reply, None).unwrap_err();
    assert!(
        matches!(
            err,
            FileError::BadArg {
                call: "file:read_file/1"
            }
        ),
        "expected BadArg, got {err:?}"
    );
}

/// `terminated` routes to `FileError::Terminated`, not `FileError::Posix`.
#[test]
fn decode_terminated_routes_to_terminated_variant() {
    let reply = error_reply(atom_term("terminated"));
    let err = parse_read_file_reply(reply, None).unwrap_err();
    assert!(
        matches!(
            err,
            FileError::Terminated {
                call: "file:read_file/1"
            }
        ),
        "expected Terminated, got {err:?}"
    );
}

/// `system_limit` routes to `FileError::SystemLimit`, not `FileError::Posix`.
#[test]
fn decode_system_limit_routes_to_system_limit_variant() {
    let reply = error_reply(atom_term("system_limit"));
    let err = parse_read_file_reply(reply, None).unwrap_err();
    assert!(
        matches!(
            err,
            FileError::SystemLimit {
                call: "file:read_file/1"
            }
        ),
        "expected SystemLimit, got {err:?}"
    );
}

/// The three non-posix atoms also route correctly through `list_dir`.
#[test]
fn list_dir_badarg_routes_to_bad_arg_variant() {
    let reply = error_reply(atom_term("badarg"));
    let err = parse_list_dir_reply(reply).unwrap_err();
    assert!(
        matches!(
            err,
            FileError::BadArg {
                call: "file:list_dir/1"
            }
        ),
        "expected BadArg from list_dir, got {err:?}"
    );
}

/// The three non-posix atoms also route correctly through `read_file_info`.
#[test]
fn read_file_info_system_limit_routes_to_system_limit_variant() {
    let reply = error_reply(atom_term("system_limit"));
    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(
            err,
            FileError::SystemLimit {
                call: "file:read_file_info/1"
            }
        ),
        "expected SystemLimit from read_file_info, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// parse_list_dir_reply -- happy paths
// ---------------------------------------------------------------------------

#[test]
fn list_dir_ok_empty_list_returns_empty_vec() {
    let reply = ok_reply(Term::Nil);
    let result = parse_list_dir_reply(reply).expect("ok empty list");
    assert!(result.is_empty());
}

#[test]
fn list_dir_ok_single_entry() {
    let reply = ok_reply(proper_list(vec![charlist("hostname")]));
    let result = parse_list_dir_reply(reply).expect("single entry");
    assert_eq!(result, vec!["hostname".to_owned()]);
}

#[test]
fn list_dir_ok_multiple_entries() {
    let reply = ok_reply(proper_list(vec![
        charlist("etc"),
        charlist("tmp"),
        charlist("var"),
    ]));
    let result = parse_list_dir_reply(reply).expect("multiple entries");
    assert_eq!(result, vec!["etc", "tmp", "var"]);
}

#[test]
fn list_dir_charlist_with_unicode_decodes() {
    // Filename with a non-ASCII character (U+00E9 = 'e' with acute).
    let reply = ok_reply(proper_list(vec![charlist("caf\u{00E9}")]));
    let result = parse_list_dir_reply(reply).expect("unicode filename");
    assert_eq!(result, vec!["caf\u{00E9}".to_owned()]);
}

// ---------------------------------------------------------------------------
// parse_list_dir_reply -- error paths
// ---------------------------------------------------------------------------

#[test]
fn list_dir_error_enoent() {
    let reply = error_reply(atom_term("enoent"));
    let err = parse_list_dir_reply(reply).unwrap_err();
    match err {
        FileError::Posix { reason, .. } => assert_eq!(reason, PosixError::Enoent),
        other => panic!("expected Posix(Enoent), got {other:?}"),
    }
}

#[test]
fn list_dir_error_enotdir() {
    let reply = error_reply(atom_term("enotdir"));
    let err = parse_list_dir_reply(reply).unwrap_err();
    match err {
        FileError::Posix { reason, .. } => assert_eq!(reason, PosixError::Enotdir),
        other => panic!("expected Posix(Enotdir), got {other:?}"),
    }
}

/// `list_dir/1`'s documented `{no_translation, Filename}` failure mode
/// (see `kernel/src/file.erl:1041`) routes to the typed
/// `FileError::NoTranslation` variant, NOT to `UnexpectedErrorReason`
/// (which is the catch-all for genuinely unclassified shapes). The
/// original latin-1 filename bytes are preserved.
#[test]
fn list_dir_error_no_translation_routes_to_typed_variant() {
    let bad_bytes = vec![0xC3u8, 0x28, 0x41, 0x42];
    let bad_bytes_ptr = bad_bytes.as_ptr();
    let reply = error_reply(Term::Tuple(vec![
        atom_term("no_translation"),
        Term::Binary(bad_bytes),
    ]));
    let err = parse_list_dir_reply(reply).unwrap_err();
    match err {
        FileError::NoTranslation { filename, .. } => {
            assert_eq!(filename, [0xC3, 0x28, 0x41, 0x42]);
            assert_eq!(filename.as_ptr(), bad_bytes_ptr);
        }
        other => panic!("expected NoTranslation, got {other:?}"),
    }
}

#[test]
fn list_dir_non_list_payload_is_unexpected() {
    let reply = ok_reply(atom_term("not_a_list"));
    let err = parse_list_dir_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn list_dir_non_charlist_filename_is_invalid() {
    // A filename that is an integer rather than a charlist.
    let reply = ok_reply(proper_list(vec![Term::Integer(42)]));
    let err = parse_list_dir_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::InvalidFilename { .. }),
        "expected InvalidFilename, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// parse_read_file_info_reply -- happy paths
// ---------------------------------------------------------------------------

#[test]
fn read_file_info_size_beyond_i32_decodes_exactly() {
    // A declared u64 size must survive the fixture encoding: values above
    // the boxed-i32 range go out as BigInt and decode to the exact value.
    let big: u64 = 5_000_000_000;
    let reply = ok_reply(file_info_tuple(big, "regular", "read", 2024));
    let info = parse_read_file_info_reply(reply).expect("large file info");
    assert_eq!(info.size, Some(big));
}

#[test]
fn read_file_info_ok_regular_file() {
    let info_tuple = file_info_tuple(1024, "regular", "read", 2024);
    let reply = ok_reply(info_tuple);
    let info = parse_read_file_info_reply(reply).expect("regular file info");
    assert_eq!(info.size, Some(1024));
    assert_eq!(info.file_type, Some(FileType::Regular));
    assert_eq!(info.access, Some(Access::Read));
    // Calendar tuple form (the default one-argument form uses {time, local}).
    let Some(FileTime::Calendar { year, .. }) = info.atime else {
        panic!(
            "expected Calendar variant for default read_file_info, got {:?}",
            info.atime
        );
    };
    assert_eq!(year, 2024);
}

#[test]
fn read_file_info_accepts_undefined_for_every_record_field() {
    let reply = ok_reply(Term::Tuple(vec![
        atom_term("file_info"),
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
        atom_term("undefined"),
    ]));

    let info = parse_read_file_info_reply(reply).expect("undefined fields are valid");
    assert_eq!(
        info,
        FileInfo {
            size: None,
            file_type: None,
            access: None,
            atime: None,
            mtime: None,
            ctime: None,
            mode: None,
            links: None,
            major_device: None,
            minor_device: None,
            inode: None,
            uid: None,
            gid: None,
        }
    );
}

#[test]
fn read_file_info_ok_directory() {
    let info_tuple = file_info_tuple(4096, "directory", "read_write", 2023);
    let reply = ok_reply(info_tuple);
    let info = parse_read_file_info_reply(reply).expect("directory info");
    assert_eq!(info.file_type, Some(FileType::Directory));
    assert_eq!(info.access, Some(Access::ReadWrite));
}

#[test]
fn read_file_info_ok_symlink() {
    let info_tuple = file_info_tuple(0, "symlink", "read", 2024);
    let reply = ok_reply(info_tuple);
    let info = parse_read_file_info_reply(reply).expect("symlink info");
    assert_eq!(info.file_type, Some(FileType::Symlink));
}

#[test]
fn read_file_info_ok_device() {
    let info_tuple = file_info_tuple(0, "device", "none", 2024);
    let reply = ok_reply(info_tuple);
    let info = parse_read_file_info_reply(reply).expect("device info");
    assert_eq!(info.file_type, Some(FileType::Device));
    assert_eq!(info.access, Some(Access::None));
}

#[test]
fn read_file_info_ok_other_type() {
    // OTP returns `other` for fifos, sockets, etc.
    let info_tuple = file_info_tuple(0, "other", "none", 2024);
    let reply = ok_reply(info_tuple);
    let info = parse_read_file_info_reply(reply).expect("other type");
    assert_eq!(info.file_type, Some(FileType::Other));
}

/// An unknown file-type atom becomes `FileType::Unknown` (forward-compat).
#[test]
fn read_file_info_unknown_file_type_becomes_unknown_variant() {
    let info_tuple = file_info_tuple(0, "future_otp_type", "read", 2024);
    let reply = ok_reply(info_tuple);
    let info = parse_read_file_info_reply(reply).expect("forward-compat type");
    assert_eq!(
        info.file_type,
        Some(FileType::Unknown("future_otp_type".to_owned())),
        "unknown file-type atom should produce FileType::Unknown, not an error"
    );
}

/// An unknown access atom surfaces as WrongFieldType (access is a closed set).
#[test]
fn read_file_info_unknown_access_atom_is_error() {
    let info_tuple = file_info_tuple(0, "regular", "future_access", 2024);
    let reply = ok_reply(info_tuple);
    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(
            err,
            FileError::WrongFieldType {
                field: "access",
                ..
            }
        ),
        "expected WrongFieldType for access, got {err:?}"
    );
}

#[test]
fn read_file_info_time_fields_decode() {
    let info_tuple = {
        let time = make_time_tuple(2024, 3, 15, 10, 30, 45);
        Term::Tuple(vec![
            atom_term("file_info"),
            Term::Integer(512),
            atom_term("regular"),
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
        ])
    };
    let reply = ok_reply(info_tuple);
    let info = parse_read_file_info_reply(reply).expect("time decode");
    let Some(FileTime::Calendar {
        year,
        month,
        day,
        hour,
        minute,
        second,
    }) = info.atime
    else {
        panic!("expected Calendar variant, got {:?}", info.atime);
    };
    assert_eq!(year, 2024);
    assert_eq!(month, 3);
    assert_eq!(day, 15);
    assert_eq!(hour, 10);
    assert_eq!(minute, 30);
    assert_eq!(second, 45);
}

// ---------------------------------------------------------------------------
// parse_read_file_info_reply -- error paths
// ---------------------------------------------------------------------------

#[test]
fn read_file_info_error_enoent() {
    let reply = error_reply(atom_term("enoent"));
    let err = parse_read_file_info_reply(reply).unwrap_err();
    match err {
        FileError::Posix { reason, .. } => assert_eq!(reason, PosixError::Enoent),
        other => panic!("expected Posix(Enoent), got {other:?}"),
    }
}

#[test]
fn read_file_info_error_eacces() {
    let reply = error_reply(atom_term("eacces"));
    let err = parse_read_file_info_reply(reply).unwrap_err();
    match err {
        FileError::Posix { reason, .. } => assert_eq!(reason, PosixError::Eacces),
        other => panic!("expected Posix(Eacces), got {other:?}"),
    }
}

#[test]
fn read_file_info_non_tuple_reply_is_unexpected() {
    let err = parse_read_file_info_reply(atom_term("badrpc")).unwrap_err();
    assert!(
        matches!(err, FileError::UnexpectedReply { .. }),
        "expected UnexpectedReply, got {err:?}"
    );
}

#[test]
fn read_file_info_wrong_tuple_size_is_malformed() {
    // A tuple that is not 14 elements.
    let reply = ok_reply(Term::Tuple(vec![atom_term("file_info"), Term::Integer(0)]));
    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::MalformedFileInfo { .. }),
        "expected MalformedFileInfo, got {err:?}"
    );
}

#[test]
fn read_file_info_wrong_tag_is_malformed() {
    // Correct arity but wrong tag atom.
    let info_tuple = {
        let time = make_time_tuple(2024, 1, 1, 0, 0, 0);
        Term::Tuple(vec![
            atom_term("not_file_info"), // wrong tag
            Term::Integer(0),
            atom_term("regular"),
            atom_term("read"),
            time.clone(),
            time.clone(),
            time,
            Term::Integer(0o644),
            Term::Integer(1),
            Term::Integer(8),
            Term::Integer(0),
            Term::Integer(0),
            Term::Integer(0),
            Term::Integer(0),
        ])
    };
    let reply = ok_reply(info_tuple);
    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::MalformedFileInfo { .. }),
        "expected MalformedFileInfo, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Improper charlist rejection -- list_dir
// ---------------------------------------------------------------------------

/// An improper charlist filename (proper codepoint prefix + non-Nil tail
/// atom) must return `Err(InvalidFilename)`, not `Ok` with the silently-
/// decoded prefix.
///
/// `[104, 105 | bad]` encodes "hi" as the head but the tail is the atom
/// `bad`, making it improper.  The decoder must reject this.
#[test]
fn list_dir_improper_charlist_filename_is_error() {
    let improper_charlist = Term::List {
        elements: vec![Term::SmallInteger(104), Term::SmallInteger(105)],
        tail: Box::new(atom_term("bad")),
    };
    let reply = ok_reply(proper_list(vec![improper_charlist]));
    let err = parse_list_dir_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::InvalidFilename { .. }),
        "expected InvalidFilename for improper charlist, got {err:?}"
    );
}

/// An improper outer listing (proper filename prefix + non-Nil tail) must
/// be rejected as `UnexpectedReply`, not silently returned as the decoded
/// prefix: a nonempty tail means the "list" is not a complete directory
/// listing.
#[test]
fn list_dir_improper_outer_list_is_error() {
    let reply = ok_reply(Term::List {
        elements: vec![charlist("etc")],
        tail: Box::new(atom_term("bad")),
    });
    let err = parse_list_dir_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::UnexpectedReply { .. }),
        "expected UnexpectedReply for improper outer list, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Timestamp field range checks -- narrowing cast correctness
// ---------------------------------------------------------------------------

/// Build a file_info tuple with a hand-crafted timestamp term.  Used to
/// inject out-of-range values into the year / month / day / time fields
/// without going through `make_time_tuple` (which takes already-typed Rust
/// values).
fn file_info_with_raw_time(time_term: Term) -> Term {
    Term::Tuple(vec![
        atom_term("file_info"),
        Term::Integer(512),
        atom_term("regular"),
        atom_term("read"),
        time_term.clone(),
        time_term.clone(),
        time_term,
        Term::Integer(0o644),
        Term::Integer(1),
        Term::Integer(8),
        Term::Integer(0),
        Term::Integer(12345),
        Term::Integer(1000),
        Term::Integer(1000),
    ])
}

/// Construct a `{{Y, M, D}, {H, Mi, S}}` timestamp term using raw `Term`
/// elements so tests can inject oversized integers.
fn raw_time_tuple(
    year: Term,
    month: Term,
    day: Term,
    hour: Term,
    minute: Term,
    second: Term,
) -> Term {
    Term::Tuple(vec![
        Term::Tuple(vec![year, month, day]),
        Term::Tuple(vec![hour, minute, second]),
    ])
}

#[test]
fn timestamp_year_over_u16_max_is_wrong_field_type() {
    // Year field carries 65536 (> u16::MAX).  Before the fix this silently
    // truncated to 0; after the fix it surfaces as WrongFieldType.
    let time = raw_time_tuple(
        Term::Integer(65536), // i32 value 65536 > u16::MAX
        Term::Integer(1),
        Term::Integer(1),
        Term::Integer(0),
        Term::Integer(0),
        Term::Integer(0),
    );
    let reply = ok_reply(file_info_with_raw_time(time));
    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::WrongFieldType { .. }),
        "expected WrongFieldType for year 65536, got {err:?}"
    );
}

#[test]
fn timestamp_month_over_u8_max_is_wrong_field_type() {
    // Month field carries 256 (> u8::MAX).  Before the fix this silently
    // truncated to 0; after the fix it surfaces as WrongFieldType.
    let time = raw_time_tuple(
        Term::Integer(2024),
        Term::Integer(256),
        Term::Integer(1),
        Term::Integer(0),
        Term::Integer(0),
        Term::Integer(0),
    );
    let reply = ok_reply(file_info_with_raw_time(time));
    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::WrongFieldType { .. }),
        "expected WrongFieldType for month 256, got {err:?}"
    );
}

#[test]
fn timestamp_second_over_u8_max_is_wrong_field_type() {
    // Second field carries 256 (> u8::MAX).  Before the fix this silently
    // truncated to 0; after the fix it surfaces as WrongFieldType.
    let time = raw_time_tuple(
        Term::Integer(2024),
        Term::Integer(3),
        Term::Integer(15),
        Term::Integer(10),
        Term::Integer(30),
        Term::Integer(256),
    );
    let reply = ok_reply(file_info_with_raw_time(time));
    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::WrongFieldType { .. }),
        "expected WrongFieldType for second 256, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Calendar domain checks -- integer widths that fit u8/u16 but lie outside
// the calendar:datetime() domains the FileTime::Calendar contract documents
// (month 1-12, day 1-31, hour 0-23, minute 0-59, second 0-60).
// ---------------------------------------------------------------------------

#[test]
fn timestamp_month_thirteen_is_wrong_field_type() {
    let time = raw_time_tuple(
        Term::Integer(2024),
        Term::Integer(13),
        Term::Integer(1),
        Term::Integer(0),
        Term::Integer(0),
        Term::Integer(0),
    );
    let reply = ok_reply(file_info_with_raw_time(time));
    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::WrongFieldType { .. }),
        "expected WrongFieldType for month 13, got {err:?}"
    );
}

#[test]
fn timestamp_day_zero_is_wrong_field_type() {
    let time = raw_time_tuple(
        Term::Integer(2024),
        Term::Integer(3),
        Term::Integer(0),
        Term::Integer(0),
        Term::Integer(0),
        Term::Integer(0),
    );
    let reply = ok_reply(file_info_with_raw_time(time));
    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::WrongFieldType { .. }),
        "expected WrongFieldType for day 0, got {err:?}"
    );
}

#[test]
fn timestamp_hour_twentyfour_is_wrong_field_type() {
    let time = raw_time_tuple(
        Term::Integer(2024),
        Term::Integer(3),
        Term::Integer(15),
        Term::Integer(24),
        Term::Integer(0),
        Term::Integer(0),
    );
    let reply = ok_reply(file_info_with_raw_time(time));
    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::WrongFieldType { .. }),
        "expected WrongFieldType for hour 24, got {err:?}"
    );
}

#[test]
fn timestamp_minute_sixty_is_wrong_field_type() {
    let time = raw_time_tuple(
        Term::Integer(2024),
        Term::Integer(3),
        Term::Integer(15),
        Term::Integer(10),
        Term::Integer(60),
        Term::Integer(0),
    );
    let reply = ok_reply(file_info_with_raw_time(time));
    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::WrongFieldType { .. }),
        "expected WrongFieldType for minute 60, got {err:?}"
    );
}

#[test]
fn timestamp_second_sixtyone_is_wrong_field_type() {
    let time = raw_time_tuple(
        Term::Integer(2024),
        Term::Integer(3),
        Term::Integer(15),
        Term::Integer(10),
        Term::Integer(30),
        Term::Integer(61),
    );
    let reply = ok_reply(file_info_with_raw_time(time));
    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::WrongFieldType { .. }),
        "expected WrongFieldType for second 61, got {err:?}"
    );
}

/// Second 60 is a legal leap second per the `FileTime::Calendar` contract
/// ("0-59, or 60 for a leap second"); it must still decode.
#[test]
fn timestamp_leap_second_sixty_is_calendar() {
    let time = raw_time_tuple(
        Term::Integer(2024),
        Term::Integer(6),
        Term::Integer(30),
        Term::Integer(23),
        Term::Integer(59),
        Term::Integer(60),
    );
    let reply = ok_reply(file_info_with_raw_time(time));
    let info = parse_read_file_info_reply(reply).expect("leap second decode");
    match info.atime {
        Some(FileTime::Calendar { second: 60, .. }) => {}
        other => panic!("expected Calendar with second 60, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// POSIX timestamp decoding -- FileTime::Posix variant
//
// When read_file_info/2 is called with {time, posix}, OTP returns bare
// integers in the atime/mtime/ctime slots instead of calendar tuples.
// The decoder must surface FileTime::Posix { seconds } for these.
// ---------------------------------------------------------------------------

/// Build a file_info tuple with the given term in all three time slots,
/// using the same helper structure as `file_info_with_raw_time` but accepting
/// a pre-built time term.
fn file_info_with_posix_time(posix_seconds: i32) -> Term {
    let time_term = Term::Integer(posix_seconds);
    file_info_with_raw_time(time_term)
}

/// A posix-integer time value decodes to `FileTime::Posix { seconds }`.
#[test]
fn posix_timestamp_decodes_to_posix_variant() {
    let epoch_seconds: i32 = 1_700_000_000;
    let reply = ok_reply(file_info_with_posix_time(epoch_seconds));
    let info = parse_read_file_info_reply(reply).expect("posix time decode");
    match info.atime {
        Some(FileTime::Posix { seconds }) => assert_eq!(seconds, i64::from(epoch_seconds)),
        other => panic!("expected Posix variant for integer time, got {other:?}"),
    }
}

/// Zero epoch (1970-01-01T00:00:00Z) is valid.
#[test]
fn posix_timestamp_zero_is_valid() {
    let reply = ok_reply(file_info_with_posix_time(0));
    let info = parse_read_file_info_reply(reply).expect("zero posix time");
    assert!(
        matches!(info.atime, Some(FileTime::Posix { seconds: 0 })),
        "expected Posix(0), got {:?}",
        info.atime
    );
}

/// A calendar tuple continues to decode to `FileTime::Calendar`.
#[test]
fn calendar_tuple_decodes_to_calendar_variant() {
    let info_tuple = file_info_tuple(512, "regular", "read", 2025);
    let reply = ok_reply(info_tuple);
    let info = parse_read_file_info_reply(reply).expect("calendar time decode");
    assert!(
        matches!(info.atime, Some(FileTime::Calendar { year: 2025, .. })),
        "expected Calendar(2025), got {:?}",
        info.atime
    );
}

#[test]
fn posix_timestamps_preserve_distinct_atime_mtime_ctime_slots() {
    let reply = ok_reply(Term::Tuple(vec![
        atom_term("file_info"),
        Term::Integer(512),
        atom_term("regular"),
        atom_term("read"),
        Term::Integer(1_700_000_001),
        Term::Integer(1_700_000_002),
        Term::Integer(1_700_000_003),
        Term::Integer(0o644),
        Term::Integer(1),
        Term::Integer(1),
        Term::Integer(0),
        Term::Integer(100),
        Term::Integer(1000),
        Term::Integer(1000),
    ]));
    let info = parse_read_file_info_reply(reply).expect("distinct posix times decode");
    assert_eq!(
        info.atime,
        Some(FileTime::Posix {
            seconds: 1_700_000_001
        })
    );
    assert_eq!(
        info.mtime,
        Some(FileTime::Posix {
            seconds: 1_700_000_002
        })
    );
    assert_eq!(
        info.ctime,
        Some(FileTime::Posix {
            seconds: 1_700_000_003
        })
    );
}

#[test]
fn calendar_timestamps_preserve_distinct_atime_mtime_ctime_slots() {
    let reply = ok_reply(Term::Tuple(vec![
        atom_term("file_info"),
        Term::Integer(512),
        atom_term("regular"),
        atom_term("read"),
        raw_time_tuple(
            Term::Integer(2024),
            Term::SmallInteger(1),
            Term::SmallInteger(2),
            Term::SmallInteger(3),
            Term::SmallInteger(4),
            Term::SmallInteger(5),
        ),
        raw_time_tuple(
            Term::Integer(2025),
            Term::SmallInteger(6),
            Term::SmallInteger(7),
            Term::SmallInteger(8),
            Term::SmallInteger(9),
            Term::SmallInteger(10),
        ),
        raw_time_tuple(
            Term::Integer(2026),
            Term::SmallInteger(11),
            Term::SmallInteger(12),
            Term::SmallInteger(13),
            Term::SmallInteger(14),
            Term::SmallInteger(15),
        ),
        Term::Integer(0o644),
        Term::Integer(1),
        Term::Integer(1),
        Term::Integer(0),
        Term::Integer(100),
        Term::Integer(1000),
        Term::Integer(1000),
    ]));
    let info = parse_read_file_info_reply(reply).expect("distinct calendar times decode");
    assert_eq!(
        info.atime,
        Some(FileTime::Calendar {
            year: 2024,
            month: 1,
            day: 2,
            hour: 3,
            minute: 4,
            second: 5,
        })
    );
    assert_eq!(
        info.mtime,
        Some(FileTime::Calendar {
            year: 2025,
            month: 6,
            day: 7,
            hour: 8,
            minute: 9,
            second: 10,
        })
    );
    assert_eq!(
        info.ctime,
        Some(FileTime::Calendar {
            year: 2026,
            month: 11,
            day: 12,
            hour: 13,
            minute: 14,
            second: 15,
        })
    );
}

// ---------------------------------------------------------------------------
// BigInt POSIX timestamps -- post-2038 range
//
// OTP uses enif_make_int64 for file time fields
// (prim_file_nif.c:996-1016), clamped to
// EFILE_MIN_FILETIME (-2145916800) and EFILE_MAX_FILETIME (253402300799).
// Any value exceeding i32::MAX is encoded as SMALL_BIG_EXT over the
// distribution wire and decoded by erly-etf as Term::BigInt.  The
// decoder must handle this variant; falling through to the calendar-tuple
// branch produces WrongFieldType instead.
// ---------------------------------------------------------------------------

fn bigint_term(sign: Sign, digits: Vec<u8>) -> Term {
    Term::BigInt(BigInt { sign, digits })
}

/// EFILE_MAX_FILETIME (253402300799) arrives as BigInt; must decode to
/// FileTime::Posix with the correct seconds value.
#[test]
fn posix_timestamp_bigint_max_filetime_decodes() {
    // 253402300799 in little-endian base-256: [127, 65, 244, 255, 58]
    let time_term = bigint_term(Sign::Positive, vec![127, 65, 244, 255, 58]);
    let reply = ok_reply(file_info_with_raw_time(time_term));
    let info = parse_read_file_info_reply(reply).expect("BigInt max filetime");
    match info.atime {
        Some(FileTime::Posix { seconds }) => assert_eq!(seconds, 253_402_300_799_i64),
        other => panic!("expected Posix(253402300799), got {other:?}"),
    }
}

/// A timestamp just above i32::MAX (2147483648) arrives as BigInt.
#[test]
fn posix_timestamp_bigint_just_above_i32_max_decodes() {
    // 2147483648 = i32::MAX + 1; little-endian bytes [0, 0, 0, 128].
    let time_term = bigint_term(Sign::Positive, vec![0, 0, 0, 128]);
    let reply = ok_reply(file_info_with_raw_time(time_term));
    let info = parse_read_file_info_reply(reply).expect("BigInt just above i32::MAX");
    match info.atime {
        Some(FileTime::Posix { seconds }) => assert_eq!(seconds, 2_147_483_648_i64),
        other => panic!("expected Posix(2147483648), got {other:?}"),
    }
}

/// EFILE_MIN_FILETIME (-2145916800) arrives as a negative BigInt.
#[test]
fn posix_timestamp_bigint_min_filetime_decodes() {
    // -2145916800: magnitude little-endian bytes [128, 23, 232, 127]
    let time_term = bigint_term(Sign::Negative, vec![128, 23, 232, 127]);
    let reply = ok_reply(file_info_with_raw_time(time_term));
    let info = parse_read_file_info_reply(reply).expect("BigInt min filetime");
    match info.atime {
        Some(FileTime::Posix { seconds }) => assert_eq!(seconds, -2_145_916_800_i64),
        other => panic!("expected Posix(-2145916800), got {other:?}"),
    }
}

/// A BigInt that overflows i64 must surface a typed error, never silently
/// truncate.
#[test]
fn posix_timestamp_bigint_overflow_i64_is_wrong_field_type() {
    // 9-byte BigInt -- magnitude does not fit in i64.
    let time_term = bigint_term(Sign::Positive, vec![1, 0, 0, 0, 0, 0, 0, 0, 1]);
    let reply = ok_reply(file_info_with_raw_time(time_term));
    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::WrongFieldType { .. }),
        "expected WrongFieldType for overflowing BigInt, got {err:?}"
    );
}

// Suppress dead-code warning for FileInfo and FileTime in tests.
#[allow(dead_code)]
fn _use_types(_: FileInfo, _: FileTime) {}

// ===========================================================================
// BadRpc detection -- every parse_*_reply must surface FileError::BadRpc
// before attempting shape-level decoding.
//
// OTP's rpc:call/4 wraps remote crashes and nodedown in {badrpc, Reason}
// (rpc.erl::execute_call/3 lines 306-323). Without first-check detection,
// a {badrpc, nodedown} 2-tuple would be fed to split_ok_error_tuple, tagged
// "badrpc", and hit the unreachable!() arm -- a panic instead of a typed error.
// ===========================================================================

fn badrpc(reason: Term) -> Term {
    Term::Tuple(vec![atom_term("badrpc"), reason])
}

fn binary_reason() -> (Term, *const u8) {
    let bytes = vec![1, 2, 3, 4];
    let allocation = bytes.as_ptr();
    (Term::Binary(bytes), allocation)
}

fn assert_binary_reason_moved(error: FileError, call: &'static str, allocation: *const u8) {
    let FileError::BadRpc {
        call: got_call,
        reason,
    } = error
    else {
        panic!("expected BadRpc");
    };
    assert_eq!(got_call, call);
    let Term::Binary(bytes) = reason.as_ref() else {
        panic!("expected binary reason");
    };
    assert_eq!(bytes.as_ptr(), allocation);
}

#[test]
fn read_file_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_read_file_reply(reply, None).unwrap_err();
    assert!(
        matches!(
            err,
            FileError::BadRpc {
                call: "file:read_file/1",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn read_file_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let error = parse_read_file_reply(badrpc(reason), None).unwrap_err();
    assert_binary_reason_moved(error, "file:read_file/1", allocation);
}

#[test]
fn read_file_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_read_file_reply(badrpc(reason.clone()), None).unwrap_err();
    let FileError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn list_dir_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_list_dir_reply(reply).unwrap_err();
    assert!(
        matches!(
            err,
            FileError::BadRpc {
                call: "file:list_dir/1",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn list_dir_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let error = parse_list_dir_reply(badrpc(reason)).unwrap_err();
    assert_binary_reason_moved(error, "file:list_dir/1", allocation);
}

#[test]
fn list_dir_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_list_dir_reply(badrpc(reason.clone())).unwrap_err();
    let FileError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn read_file_info_badrpc_nodedown_surfaces_bad_rpc() {
    let reply = badrpc(atom_term("nodedown"));
    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(
            err,
            FileError::BadRpc {
                call: "file:read_file_info/1",
                ..
            }
        ),
        "expected BadRpc, got {err:?}"
    );
}

#[test]
fn read_file_info_badrpc_moves_reason_storage() {
    let (reason, allocation) = binary_reason();
    let error = parse_read_file_info_reply(badrpc(reason)).unwrap_err();
    assert_binary_reason_moved(error, "file:read_file_info/1", allocation);
}

#[test]
fn read_file_info_badrpc_exit_preserves_reason() {
    let reason = Term::Tuple(vec![atom_term("EXIT"), atom_term("system_limit")]);
    let err = parse_read_file_info_reply(badrpc(reason.clone())).unwrap_err();
    let FileError::BadRpc { reason: got, .. } = err else {
        panic!("expected BadRpc");
    };
    assert_eq!(*got, reason);
}

#[test]
fn mutation_reply_accepts_ok_for_every_new_call() {
    for call in [
        "file:write_file/2",
        "file:write_file/3",
        "file:delete/1",
        "file:rename/2",
        "file:make_dir/1",
        "file:del_dir/1",
        "file:change_owner/2",
        "file:change_mode/2",
        "file:change_time/2",
        "file:make_link/2",
        "file:make_symlink/2",
    ] {
        parse_mutation_reply(atom_term("ok"), call).unwrap_or_else(|error| {
            panic!("{call} should accept ok, got {error:?}");
        });
    }
}

#[test]
fn mutation_reply_routes_documented_errors_and_preserves_call() {
    let cases = [
        ("badarg", "file:change_mode/2"),
        ("terminated", "file:write_file/2"),
        ("system_limit", "file:write_file/3"),
        ("eexist", "file:make_symlink/2"),
        ("enoent", "file:delete/1"),
    ];
    for (reason, call) in cases {
        let error = parse_mutation_reply(error_reply(atom_term(reason)), call).unwrap_err();
        match (reason, error) {
            ("badarg", FileError::BadArg { call: got })
            | ("terminated", FileError::Terminated { call: got })
            | ("system_limit", FileError::SystemLimit { call: got }) => assert_eq!(got, call),
            (
                "eexist" | "enoent",
                FileError::Posix {
                    call: got,
                    reason: _,
                },
            ) => assert_eq!(got, call),
            (_, other) => panic!("wrong error for {call}: {other:?}"),
        }
    }
}

#[test]
fn mutation_reply_rejects_wrong_success_and_error_shapes() {
    let error = parse_mutation_reply(atom_term("true"), "file:delete/1").unwrap_err();
    assert!(matches!(error, FileError::UnexpectedReply { .. }));

    let error = parse_mutation_reply(
        Term::Tuple(vec![atom_term("error"), Term::Tuple(vec![])]),
        "file:rename/2",
    )
    .unwrap_err();
    assert!(matches!(error, FileError::UnexpectedErrorReason { .. }));
}

#[test]
fn mutation_reply_detects_badrpc_before_shape_decoding() {
    let error = parse_mutation_reply(badrpc(atom_term("nodedown")), "file:make_dir/1").unwrap_err();
    assert!(matches!(
        error,
        FileError::BadRpc {
            call: "file:make_dir/1",
            ..
        }
    ));
}

#[test]
fn mutation_reply_moves_badrpc_reason_storage() {
    let (reason, allocation) = binary_reason();
    let error = parse_mutation_reply(badrpc(reason), "file:rename/2").unwrap_err();
    assert_binary_reason_moved(error, "file:rename/2", allocation);
}

#[test]
fn read_link_decodes_unicode_and_empty_targets() {
    assert_eq!(
        parse_read_link_reply(ok_reply(charlist("../caf\u{e9}"))).unwrap(),
        "../caf\u{e9}"
    );
    assert_eq!(parse_read_link_reply(ok_reply(Term::Nil)).unwrap(), "");
}

#[test]
fn read_link_routes_errors_and_rejects_non_charlists() {
    let error = parse_read_link_reply(error_reply(atom_term("einval"))).unwrap_err();
    assert!(matches!(
        error,
        FileError::Posix {
            call: "file:read_link/1",
            reason: PosixError::Einval,
        }
    ));

    let error = parse_read_link_reply(ok_reply(Term::Binary(b"raw".to_vec()))).unwrap_err();
    assert!(matches!(
        error,
        FileError::InvalidFilename {
            call: "file:read_link/1",
            ..
        }
    ));
}

#[test]
fn read_link_detects_badrpc() {
    let error = parse_read_link_reply(badrpc(atom_term("nodedown"))).unwrap_err();
    assert!(matches!(error, FileError::BadRpc { .. }));
}

#[test]
fn read_link_moves_badrpc_reason_storage() {
    let (reason, allocation) = binary_reason();
    let error = parse_read_link_reply(badrpc(reason)).unwrap_err();
    assert_binary_reason_moved(error, "file:read_link/1", allocation);
}

#[test]
fn read_link_info_decodes_symlink_and_exact_call_label() {
    let info = parse_file_info_reply(
        ok_reply(file_info_tuple(7, "symlink", "read_write", 2026)),
        "file:read_link_info/2",
    )
    .unwrap();
    assert_eq!(info.file_type, Some(FileType::Symlink));

    let error = parse_file_info_reply(error_reply(atom_term("enoent")), "file:read_link_info/2")
        .unwrap_err();
    assert!(matches!(
        error,
        FileError::Posix {
            call: "file:read_link_info/2",
            reason: PosixError::Enoent,
        }
    ));
}
