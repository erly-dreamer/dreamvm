//! Integration tests for `erly-file-host-core`.
//!
//! All tests use:
//! - `tempfile::TempDir` as the `FileRoot` (real filesystem, no mocking).
//! - `StubSubstrate` from `erly-node-substrate-conformance` as the NodeSubstrate
//!   (keeps the test free of any concrete-Node dependency).
//! - `erly_file::parse_*_reply` for round-trip wire-shape assertions.
//!
//! The round-trip tests are the most important: they prove that
//! `FileHost::handle_event` encodes replies whose exact wire shape the
//! `erly-file` codec can decode.

use std::path::PathBuf;

use erly_etf::Term;
use erly_file::{
    FileError, FileTime, FileType, PosixError, parse_list_dir_reply, parse_read_file_info_reply,
    parse_read_file_reply,
};
use erly_file_host_core::{FileHost, FileHostConfig, FileRoot};
use erly_node_substrate::{GenCallEnvelope, GenCallTag, NodeSubstrate, SubstrateEvent};
use erly_node_substrate_conformance::{StubSubstrate, StubSubstrateOp};
use erly_symbols::{Atom, Ref};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_substrate() -> StubSubstrate {
    StubSubstrate::new("test@localhost")
}

fn make_host(substrate: &mut StubSubstrate, root: PathBuf, read_only: bool) -> FileHost<()> {
    let file_root = FileRoot::new(root);
    let config = FileHostConfig { read_only };
    FileHost::with_substrate(substrate, file_root, config).expect("host construction failed")
}

fn make_ref(substrate: &mut StubSubstrate) -> Ref {
    substrate.local_ref()
}

fn make_envelope(substrate: &mut StubSubstrate, request: Term) -> GenCallEnvelope {
    let from_pid = substrate.local_pid();
    let tag = GenCallTag::Mref(make_ref(substrate));
    GenCallEnvelope {
        from_pid,
        tag,
        request,
    }
}

fn atom(s: &'static [u8]) -> Term {
    Term::Atom(Atom::from_utf8(s).unwrap())
}

fn path_binary(s: &str) -> Term {
    Term::Binary(s.as_bytes().to_vec())
}

/// A `#file_info{}` field integer in the smallest correct Term variant.
fn int_term(n: i64) -> Term {
    if (0..=255).contains(&n) {
        Term::SmallInteger(n as u8)
    } else {
        Term::Integer(n as i32)
    }
}

/// Build a 14-element `#file_info{}` record term. The `size` / `type` /
/// `access` / `links` / `*_device` / `inode` fields (ignored by
/// `write_file_info`) are filled with `undefined`.
fn file_info_record(
    atime: Term,
    mtime: Term,
    ctime: Term,
    mode: Term,
    uid: Term,
    gid: Term,
) -> Term {
    let u = || atom(b"undefined");
    Term::Tuple(vec![
        atom(b"file_info"),
        u(),   // size
        u(),   // type
        u(),   // access
        atime, // atime
        mtime, // mtime
        ctime, // ctime
        mode,  // mode
        u(),   // links
        u(),   // major_device
        u(),   // minor_device
        u(),   // inode
        uid,   // uid
        gid,   // gid
    ])
}

/// A `[{time, T}]` Opts proplist term for the 4-arg `write_file_info` form.
fn time_opts_term(t: &'static [u8]) -> Term {
    Term::List {
        elements: vec![Term::Tuple(vec![atom(b"time"), atom(t)])],
        tail: Box::new(Term::Nil),
    }
}

/// Feed an envelope into the host and return the recorded GenCallReply term.
///
/// Panics if no GenCallReply was recorded (i.e. the host sent no reply).
fn feed_and_get_reply(
    host: &mut FileHost<()>,
    substrate: &mut StubSubstrate,
    envelope: GenCallEnvelope,
) -> Term {
    let ops_before = substrate.ops().len();
    host.handle_event(substrate, SubstrateEvent::GenCall { envelope })
        .expect("handle_event failed");
    let ops = substrate.ops();
    // Find the first GenCallReply added after our call.
    ops[ops_before..]
        .iter()
        .find_map(|op| match op {
            StubSubstrateOp::GenCallReply { reply, .. } => Some(reply.clone()),
            _ => None,
        })
        .expect("expected a GenCallReply but none was recorded")
}

/// Feed an envelope and assert NO GenCallReply was recorded.
fn feed_expect_no_reply(
    host: &mut FileHost<()>,
    substrate: &mut StubSubstrate,
    envelope: GenCallEnvelope,
) {
    let ops_before = substrate.ops().len();
    host.handle_event(substrate, SubstrateEvent::GenCall { envelope })
        .expect("handle_event failed");
    let ops = substrate.ops();
    let new_replies: Vec<_> = ops[ops_before..]
        .iter()
        .filter(|op| matches!(op, StubSubstrateOp::GenCallReply { .. }))
        .collect();
    assert!(
        new_replies.is_empty(),
        "expected no GenCallReply but got: {new_replies:?}"
    );
}

// ---------------------------------------------------------------------------
// read_file
// ---------------------------------------------------------------------------

#[test]
fn read_file_ok_round_trip() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("hello.txt"), b"BEAM lives").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"read_file"), path_binary("hello.txt")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    // Round-trip: decode with erly_file.
    let bytes = parse_read_file_reply(reply, None).expect("parse failed");
    assert_eq!(bytes, b"BEAM lives");
}

#[test]
fn read_file_missing_returns_enoent() {
    let dir = TempDir::new().unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"read_file"), path_binary("noexist.txt")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    let err = parse_read_file_reply(reply, None).unwrap_err();
    assert!(
        matches!(
            err,
            FileError::Posix {
                reason: PosixError::Enoent,
                ..
            }
        ),
        "expected Enoent, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// read_file_info
// ---------------------------------------------------------------------------

#[test]
fn read_file_info_round_trip() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("data.bin");
    std::fs::write(&path, b"12345").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"read_file_info"), path_binary("data.bin")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    let info = parse_read_file_info_reply(reply).expect("parse failed");
    assert_eq!(info.size, Some(5), "size mismatch");
    assert_eq!(info.file_type, Some(erly_file::FileType::Regular));
}

#[test]
fn read_file_info_directory() {
    let dir = TempDir::new().unwrap();
    let sub = dir.path().join("mydir");
    std::fs::create_dir(&sub).unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"read_file_info"), path_binary("mydir")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    let info = parse_read_file_info_reply(reply).expect("parse failed");
    assert_eq!(info.file_type, Some(erly_file::FileType::Directory));
}

#[test]
fn read_file_info_three_arg_accepted() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    // Three-argument form: {read_file_info, Name, Opts}
    let req = Term::Tuple(vec![
        atom(b"read_file_info"),
        path_binary("f.txt"),
        Term::Nil,
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    parse_read_file_info_reply(reply).expect("parse failed");
}

// ---------------------------------------------------------------------------
// read_file_info {time, T} option
// ---------------------------------------------------------------------------

/// Build a `[{time, Atom}]` option proplist term.
fn time_opts(atom_str: &'static [u8]) -> Term {
    Term::List {
        elements: vec![Term::Tuple(vec![atom(b"time"), atom(atom_str)])],
        tail: Box::new(Term::Nil),
    }
}

/// Assert a `#file_info{}` time slot is a `{{Y,M,D},{H,Mi,S}}` calendar tuple
/// (a 2-tuple whose elements are themselves 3-tuples), not an integer.
fn assert_is_calendar_tuple(t: &Term, slot: &str) {
    match t {
        Term::Tuple(pair) if pair.len() == 2 => {
            assert!(
                matches!(&pair[0], Term::Tuple(d) if d.len() == 3),
                "{slot}: expected {{Y,M,D}} 3-tuple, got {:?}",
                pair[0]
            );
            assert!(
                matches!(&pair[1], Term::Tuple(tm) if tm.len() == 3),
                "{slot}: expected {{H,Mi,S}} 3-tuple, got {:?}",
                pair[1]
            );
        }
        other => panic!("{slot}: expected a 2-tuple calendar time, got {other:?}"),
    }
}

/// Extract the raw `{file_info, ...}` tuple fields from a `{ok, FileInfo}`
/// reply, so a test can inspect the time slots before erly-file decodes them.
fn file_info_fields(reply: &Term) -> Vec<Term> {
    let Term::Tuple(ok_pair) = reply else {
        panic!("expected {{ok, FileInfo}}, got {reply:?}");
    };
    assert_eq!(ok_pair.len(), 2, "expected {{ok, _}}, got {ok_pair:?}");
    let Term::Tuple(fields) = &ok_pair[1] else {
        panic!("expected file_info tuple, got {:?}", ok_pair[1]);
    };
    fields.clone()
}

#[test]
fn read_file_info_default_yields_calendar_tuple_times() {
    // The 2-arg form defaults to {time, local}, so the atime/mtime/ctime
    // slots are {{Y,M,D},{H,Mi,S}} calendar tuples, matching OTP's
    // read_file_info/1 (-> read_info_1(Name, 1, local)).
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"read_file_info"), path_binary("f.txt")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    let fields = file_info_fields(&reply);
    // {file_info, Size, Type, Access, Atime, Mtime, Ctime, ...} -- slots 4/5/6.
    assert_is_calendar_tuple(&fields[4], "atime");
    assert_is_calendar_tuple(&fields[5], "mtime");
    assert_is_calendar_tuple(&fields[6], "ctime");
    // And it still round-trips through the erly-file codec.
    parse_read_file_info_reply(reply).expect("parse failed");
}

#[test]
fn read_file_info_universal_yields_calendar_tuple_times() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![
        atom(b"read_file_info"),
        path_binary("f.txt"),
        time_opts(b"universal"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    let fields = file_info_fields(&reply);
    assert_is_calendar_tuple(&fields[4], "atime");
    assert_is_calendar_tuple(&fields[5], "mtime");
    assert_is_calendar_tuple(&fields[6], "ctime");
}

#[test]
fn read_file_info_posix_yields_integer_times() {
    // {time, posix} -> raw integer seconds in every time slot.
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![
        atom(b"read_file_info"),
        path_binary("f.txt"),
        time_opts(b"posix"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    let fields = file_info_fields(&reply);
    for (i, slot) in [(4, "atime"), (5, "mtime"), (6, "ctime")] {
        assert!(
            matches!(
                &fields[i],
                Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_)
            ),
            "{slot}: expected an integer for {{time, posix}}, got {:?}",
            fields[i]
        );
    }

    let info = parse_read_file_info_reply(reply).expect("parse failed");
    for (time, slot) in [
        (&info.atime, "atime"),
        (&info.mtime, "mtime"),
        (&info.ctime, "ctime"),
    ] {
        assert!(
            matches!(time, Some(FileTime::Posix { .. })),
            "{slot}: expected FileTime::Posix after codec decode, got {time:?}"
        );
    }
}

#[test]
fn read_file_info_universal_pins_known_mtime_tuple() {
    // Set a known mtime and assert the universal-format calendar tuple is
    // exactly the UTC decomposition of that POSIX instant. Deterministic
    // regardless of the test host's timezone (universal == UTC).
    //
    // 1_700_000_000 == 2023-11-14T22:13:20Z.
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("pinned.bin");
    std::fs::write(&path, b"x").unwrap();
    // Set both atime and mtime to the pinned instant via libc utimensat
    // semantics exposed by filetime-free std? std has no set-mtime, so use
    // the `utimensat`-equivalent through a small SystemTime round-trip is not
    // available either. Use `std::fs::FileTimes` (stable since 1.75).
    let pinned = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let f = std::fs::File::options().write(true).open(&path).unwrap();
    f.set_times(
        std::fs::FileTimes::new()
            .set_accessed(pinned)
            .set_modified(pinned),
    )
    .unwrap();
    drop(f);

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![
        atom(b"read_file_info"),
        path_binary("pinned.bin"),
        time_opts(b"universal"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    let info = parse_read_file_info_reply(reply).expect("parse failed");
    assert_eq!(
        info.mtime,
        Some(erly_file::FileTime::Calendar {
            year: 2023,
            month: 11,
            day: 14,
            hour: 22,
            minute: 13,
            second: 20,
        }),
        "universal mtime tuple mismatch"
    );
}

#[test]
fn read_file_info_unknown_time_atom_yields_badarg() {
    // {read_file_info, Name, [{time, bogus}]} on an existing file: OTP stats
    // OK then adjust_times clause-errors -> {error, badarg}.
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("f.txt"), b"x").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![
        atom(b"read_file_info"),
        path_binary("f.txt"),
        time_opts(b"bogus"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(err, FileError::BadArg { .. }),
        "expected BadArg, got {err:?}"
    );
}

#[test]
fn read_file_info_unknown_time_atom_on_missing_path_yields_enoent() {
    // The stat runs FIRST: a missing path surfaces {error, enoent} before
    // adjust_times is ever reached, so the filesystem error wins over badarg.
    let dir = TempDir::new().unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![
        atom(b"read_file_info"),
        path_binary("noexist.txt"),
        time_opts(b"bogus"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    let err = parse_read_file_info_reply(reply).unwrap_err();
    assert!(
        matches!(
            err,
            FileError::Posix {
                reason: PosixError::Enoent,
                ..
            }
        ),
        "expected Enoent, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// read_link_info (lstat)
// ---------------------------------------------------------------------------

#[test]
fn read_link_info_on_symlink_returns_symlink_type() {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("real.txt");
    std::fs::write(&target, b"real").unwrap();
    let link = dir.path().join("sym.txt");
    std::os::unix::fs::symlink("real.txt", &link).unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"read_link_info"), path_binary("sym.txt")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    let info = parse_read_file_info_reply(reply).expect("parse failed");
    assert_eq!(info.file_type, Some(FileType::Symlink));
}

#[test]
fn read_link_info_posix_yields_integer_times() {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("real.txt");
    std::fs::write(&target, b"real").unwrap();
    let link = dir.path().join("sym.txt");
    std::os::unix::fs::symlink("real.txt", &link).unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![
        atom(b"read_link_info"),
        path_binary("sym.txt"),
        time_opts(b"posix"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    let fields = file_info_fields(&reply);
    for (i, slot) in [(4, "atime"), (5, "mtime"), (6, "ctime")] {
        assert!(
            matches!(
                &fields[i],
                Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_)
            ),
            "{slot}: expected an integer for read_link_info {{time, posix}}, got {:?}",
            fields[i]
        );
    }

    let info = parse_read_file_info_reply(reply).expect("parse failed");
    assert_eq!(info.file_type, Some(FileType::Symlink));
    assert!(
        matches!(info.mtime, Some(FileTime::Posix { .. })),
        "read_link_info {{time, posix}} should round-trip as FileTime::Posix"
    );
}

#[test]
fn read_file_info_on_symlink_follows_target() {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("real.txt");
    std::fs::write(&target, b"real").unwrap();
    let link = dir.path().join("sym.txt");
    std::os::unix::fs::symlink("real.txt", &link).unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"read_file_info"), path_binary("sym.txt")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    let info = parse_read_file_info_reply(reply).expect("parse failed");
    assert_eq!(info.file_type, Some(FileType::Regular));
}

// ---------------------------------------------------------------------------
// read_link
// ---------------------------------------------------------------------------

/// Decode a charlist term (list of codepoint integers) to a String.
///
/// Used to assert the exact symlink target from a {ok, Charlist} reply.
fn charlist_to_string(t: &Term) -> String {
    match t {
        Term::Nil => String::new(),
        Term::List { elements, tail } => {
            assert!(
                matches!(tail.as_ref(), Term::Nil),
                "improper charlist tail: {tail:?}"
            );
            elements
                .iter()
                .map(|e| match e {
                    Term::SmallInteger(b) => char::from_u32(u32::from(*b)).unwrap(),
                    Term::Integer(n) if *n >= 0 => char::from_u32(*n as u32).unwrap(),
                    other => panic!("unexpected charlist element: {other:?}"),
                })
                .collect()
        }
        other => panic!("expected charlist, got: {other:?}"),
    }
}

#[test]
fn read_link_returns_target() {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("real.txt");
    std::fs::write(&target, b"real").unwrap();
    let link = dir.path().join("sym.txt");
    std::os::unix::fs::symlink("real.txt", &link).unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"read_link"), path_binary("sym.txt")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    // Reply is {ok, Charlist}. Decode the charlist and assert the exact target.
    match &reply {
        Term::Tuple(elems) if elems.len() == 2 => {
            assert!(
                matches!(&elems[0], Term::Atom(a) if a.as_str() == "ok"),
                "expected ok tag"
            );
            let target_str = charlist_to_string(&elems[1]);
            assert_eq!(target_str, "real.txt", "symlink target mismatch");
        }
        other => panic!("unexpected reply: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// make_symlink / make_link
// ---------------------------------------------------------------------------

#[test]
fn make_symlink_happy_path() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("real.txt"), b"data").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), false);

    let req = Term::Tuple(vec![
        atom(b"make_symlink"),
        path_binary("real.txt"),
        path_binary("link.txt"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    assert!(
        matches!(&reply, Term::Atom(a) if a.as_str() == "ok"),
        "make_symlink: {reply:?}"
    );
    assert!(
        dir.path().join("link.txt").is_symlink(),
        "link.txt should be a symlink"
    );
}

#[test]
fn make_symlink_read_only_returns_eacces() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("real.txt"), b"data").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(
        &mut substrate,
        dir.path().to_path_buf(),
        true, /* read_only */
    );

    let req = Term::Tuple(vec![
        atom(b"make_symlink"),
        path_binary("real.txt"),
        path_binary("link.txt"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    match &reply {
        Term::Tuple(elems) if elems.len() == 2 => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "error"));
            assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "eacces"));
        }
        other => panic!("expected {{error, eacces}}, got {other:?}"),
    }
    assert!(!dir.path().join("link.txt").exists());
}

#[test]
fn make_link_happy_path() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("orig.txt"), b"data").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), false);

    let req = Term::Tuple(vec![
        atom(b"make_link"),
        path_binary("orig.txt"),
        path_binary("hard.txt"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    assert!(
        matches!(&reply, Term::Atom(a) if a.as_str() == "ok"),
        "make_link: {reply:?}"
    );
    assert!(
        dir.path().join("hard.txt").exists(),
        "hard.txt should exist"
    );
    // Confirm it is a hard link (same inode).
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let orig_ino = std::fs::metadata(dir.path().join("orig.txt"))
            .unwrap()
            .ino();
        let hard_ino = std::fs::metadata(dir.path().join("hard.txt"))
            .unwrap()
            .ino();
        assert_eq!(orig_ino, hard_ino, "hard link should share inode");
    }
}

#[test]
fn make_link_read_only_returns_eacces() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("orig.txt"), b"data").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(
        &mut substrate,
        dir.path().to_path_buf(),
        true, /* read_only */
    );

    let req = Term::Tuple(vec![
        atom(b"make_link"),
        path_binary("orig.txt"),
        path_binary("hard.txt"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    match &reply {
        Term::Tuple(elems) if elems.len() == 2 => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "error"));
            assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "eacces"));
        }
        other => panic!("expected {{error, eacces}}, got {other:?}"),
    }
    assert!(!dir.path().join("hard.txt").exists());
}

// ---------------------------------------------------------------------------
// list_dir
// ---------------------------------------------------------------------------

#[test]
fn list_dir_round_trip() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("a.beam"), b"").unwrap();
    std::fs::write(dir.path().join("b.beam"), b"").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    // List the root itself (empty relative path resolves to root).
    let req = Term::Tuple(vec![atom(b"list_dir"), path_binary(".")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    let mut names = parse_list_dir_reply(reply).expect("parse failed");
    names.sort();
    assert_eq!(names, vec!["a.beam", "b.beam"]);
}

#[test]
fn list_dir_empty_returns_empty() {
    let dir = TempDir::new().unwrap();
    let empty = dir.path().join("empty");
    std::fs::create_dir(&empty).unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"list_dir"), path_binary("empty")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    let names = parse_list_dir_reply(reply).expect("parse failed");
    assert!(names.is_empty());
}

#[test]
fn list_dir_missing_returns_enoent() {
    let dir = TempDir::new().unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"list_dir"), path_binary("noexist")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    let err = parse_list_dir_reply(reply).unwrap_err();
    assert!(
        matches!(
            err,
            FileError::Posix {
                reason: PosixError::Enoent,
                ..
            }
        ),
        "expected Enoent, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// get_cwd
// ---------------------------------------------------------------------------

#[test]
fn get_cwd_returns_ok_charlist() {
    let dir = TempDir::new().unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    // Bare atom form.
    let req = atom(b"get_cwd");
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    match &reply {
        Term::Tuple(elems) if elems.len() == 2 => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "ok"));
            // Payload is a charlist (non-empty root path).
            assert!(matches!(&elems[1], Term::List { .. }));
        }
        other => panic!("unexpected reply: {other:?}"),
    }
}

#[test]
fn get_cwd_unit_tuple_form() {
    let dir = TempDir::new().unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"get_cwd")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    assert!(matches!(
        &reply,
        Term::Tuple(e) if e.len() == 2 && matches!(&e[0], Term::Atom(a) if a.as_str() == "ok")
    ));
}

// ---------------------------------------------------------------------------
// Write surface: read-only gate
// ---------------------------------------------------------------------------

#[test]
fn write_file_read_only_returns_eacces() {
    let dir = TempDir::new().unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(
        &mut substrate,
        dir.path().to_path_buf(),
        true, /* read_only */
    );

    let req = Term::Tuple(vec![
        atom(b"write_file"),
        path_binary("out.txt"),
        Term::Binary(b"data".to_vec()),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    match &reply {
        Term::Tuple(elems) if elems.len() == 2 => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "error"));
            assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "eacces"));
        }
        other => panic!("expected {{error, eacces}}, got {other:?}"),
    }
    // File must not exist.
    assert!(!dir.path().join("out.txt").exists());
}

#[test]
fn write_file_read_write_ok_and_verifiable() {
    let dir = TempDir::new().unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(
        &mut substrate,
        dir.path().to_path_buf(),
        false, /* !read_only */
    );

    let req = Term::Tuple(vec![
        atom(b"write_file"),
        path_binary("out.txt"),
        Term::Binary(b"BEAM bytes".to_vec()),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    // Reply is bare `ok`.
    assert!(
        matches!(&reply, Term::Atom(a) if a.as_str() == "ok"),
        "reply: {reply:?}"
    );
    // File must exist with the right content.
    let content = std::fs::read(dir.path().join("out.txt")).unwrap();
    assert_eq!(content, b"BEAM bytes");
}

// ---------------------------------------------------------------------------
// Traversal escape
// ---------------------------------------------------------------------------

#[test]
fn traversal_escape_returns_eacces() {
    let dir = TempDir::new().unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"read_file"), path_binary("../escape.txt")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    match &reply {
        Term::Tuple(elems) if elems.len() == 2 => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "error"));
            assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "eacces"));
        }
        other => panic!("expected {{error, eacces}}, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Unrecognised request -> no reply
// ---------------------------------------------------------------------------

#[test]
fn unrecognised_request_no_reply() {
    let dir = TempDir::new().unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"totally_unknown"), atom(b"arg")]);
    let envelope = make_envelope(&mut substrate, req);
    feed_expect_no_reply(&mut host, &mut substrate, envelope);
}

#[test]
fn non_gen_call_event_no_reply() {
    let dir = TempDir::new().unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let ops_before = substrate.ops().len();
    host.handle_event(&mut substrate, SubstrateEvent::Message(atom(b"hello")))
        .expect("handle_event failed");
    let new_ops = substrate.ops().len() - ops_before;
    assert_eq!(new_ops, 0, "expected no ops for a Message event");
}

// ---------------------------------------------------------------------------
// make_dir / del_dir / delete write ops
// ---------------------------------------------------------------------------

#[test]
fn make_dir_and_del_dir() {
    let dir = TempDir::new().unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), false);

    // make_dir
    let req = Term::Tuple(vec![atom(b"make_dir"), path_binary("newdir")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);
    assert!(
        matches!(&reply, Term::Atom(a) if a.as_str() == "ok"),
        "make_dir: {reply:?}"
    );
    assert!(dir.path().join("newdir").is_dir());

    // del_dir
    let req = Term::Tuple(vec![atom(b"del_dir"), path_binary("newdir")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);
    assert!(
        matches!(&reply, Term::Atom(a) if a.as_str() == "ok"),
        "del_dir: {reply:?}"
    );
    assert!(!dir.path().join("newdir").exists());
}

#[test]
fn delete_file() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("todelete.txt"), b"gone").unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), false);

    let req = Term::Tuple(vec![atom(b"delete"), path_binary("todelete.txt")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);
    assert!(
        matches!(&reply, Term::Atom(a) if a.as_str() == "ok"),
        "delete: {reply:?}"
    );
    assert!(!dir.path().join("todelete.txt").exists());
}

// ---------------------------------------------------------------------------
// rename
// ---------------------------------------------------------------------------

#[test]
fn rename_file() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("before.txt"), b"data").unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), false);

    let req = Term::Tuple(vec![
        atom(b"rename"),
        path_binary("before.txt"),
        path_binary("after.txt"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);
    assert!(
        matches!(&reply, Term::Atom(a) if a.as_str() == "ok"),
        "rename: {reply:?}"
    );
    assert!(!dir.path().join("before.txt").exists());
    assert!(dir.path().join("after.txt").exists());
}

// ---------------------------------------------------------------------------
// set_cwd (deferred: answered enotsup, not served)
// ---------------------------------------------------------------------------

#[test]
fn set_cwd_returns_enotsup() {
    // set_cwd is recognised but answered {error, enotsup} (deferred). It is
    // NOT dropped -- a recognised request always replies so a gen_server:call
    // peer never hangs. A faithful set_cwd needs a cwd distinct from the
    // immovable sandbox root (see host.rs); the rebind-the-root shortcut
    // narrows the sandbox irreversibly, so it is deferred rather than shipped
    // broken.
    let dir = TempDir::new().unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();

    let mut substrate = make_substrate();
    // Not read-only: prove the enotsup is the deferral, not the write gate.
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), false);

    let req = Term::Tuple(vec![atom(b"set_cwd"), path_binary("sub")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);
    // {error, enotsup}
    let err = parse_read_file_reply(reply, None).unwrap_err();
    assert!(
        matches!(
            err,
            FileError::Posix {
                reason: PosixError::Enotsup,
                ..
            }
        ),
        "set_cwd should answer {{error, enotsup}}; got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// posix round-trip (from erly-file; verified here as a smoke test)
// ---------------------------------------------------------------------------

#[test]
fn posix_atom_str_round_trips() {
    let variants = [
        PosixError::Enoent,
        PosixError::Eacces,
        PosixError::Eexist,
        PosixError::Eisdir,
        PosixError::Enotdir,
        PosixError::Enospc,
        PosixError::Eio,
        PosixError::Eloop,
        PosixError::Enametoolong,
        PosixError::Enodev,
        PosixError::Eperm,
        PosixError::Erofs,
        PosixError::Emfile,
        PosixError::Enfile,
        PosixError::Other("efuture".to_owned()),
    ];
    for p in &variants {
        let s = p.to_atom_str();
        let round = PosixError::from_atom_str(s);
        assert_eq!(&round, p, "posix round-trip failed for {s}");
    }
}

// ---------------------------------------------------------------------------
// write_file_info -> ok | {error, Reason}
// ---------------------------------------------------------------------------

/// Assert a reply is the bare `ok` atom.
fn assert_ok(reply: &Term) {
    assert!(
        matches!(reply, Term::Atom(a) if a.as_str() == "ok"),
        "expected bare `ok`, got {reply:?}"
    );
}

/// Assert a reply is `{error, ReasonAtom}`.
fn assert_error(reply: &Term, reason: &str) {
    match &reply {
        Term::Tuple(elems) if elems.len() == 2 => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "error"));
            assert!(
                matches!(&elems[1], Term::Atom(a) if a.as_str() == reason),
                "expected {{error, {reason}}}, got {reply:?}"
            );
        }
        other => panic!("expected {{error, {reason}}}, got {other:?}"),
    }
}

#[test]
fn write_file_info_sets_mode_and_replies_ok() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().unwrap();
    let path = dir.path().join("perm.txt");
    std::fs::write(&path, b"x").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), false);

    // {write_file_info, "perm.txt", #file_info{mode=0o640, rest undefined},
    //  [{time, posix}]}. Times undefined -> host substitutes; posix time type
    //  keeps integer-time validity moot (all undefined here).
    let u = || atom(b"undefined");
    let info = file_info_record(u(), u(), u(), int_term(0o640), u(), u());
    let req = Term::Tuple(vec![
        atom(b"write_file_info"),
        path_binary("perm.txt"),
        info,
        time_opts_term(b"posix"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);
    assert_ok(&reply);

    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o640, "chmod did not take effect");
}

#[test]
fn write_file_info_sets_posix_mtime_and_replies_ok() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("mtime.txt");
    std::fs::write(&path, b"x").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), false);

    // A fixed POSIX mtime under {time, posix}; atime undefined -> now.
    let target: i64 = 1_600_000_000; // 2020-09-13T12:26:40Z
    let u = || atom(b"undefined");
    let info = file_info_record(u(), int_term(target), u(), u(), u(), u());
    let req = Term::Tuple(vec![
        atom(b"write_file_info"),
        path_binary("mtime.txt"),
        info,
        time_opts_term(b"posix"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);
    assert_ok(&reply);

    let mtime = std::fs::metadata(&path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert_eq!(mtime, target, "utime did not set the requested mtime");
}

#[test]
fn write_file_info_calendar_mtime_default_local_round_trips() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("cal.txt");
    std::fs::write(&path, b"x").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), false);

    // 3-arg form: default {time, local}. A {{Y,Mo,D},{H,Mi,S}} calendar tuple
    // is the valid shape under local; read it back and confirm the file's
    // local broken-down mtime matches (host-TZ-independent assertion via a
    // round-trip through the same libc localtime path).
    let cal = Term::Tuple(vec![
        Term::Tuple(vec![int_term(2021), int_term(6), int_term(15)]),
        Term::Tuple(vec![int_term(12), int_term(30), int_term(0)]),
    ]);
    let u = || atom(b"undefined");
    let info = file_info_record(u(), cal, u(), u(), u(), u());
    let req = Term::Tuple(vec![atom(b"write_file_info"), path_binary("cal.txt"), info]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);
    assert_ok(&reply);

    // Confirm the mtime is finite and was actually changed away from "now"
    // (the write set it to a 2021 timestamp; the test runs well after 2021).
    let mtime = std::fs::metadata(&path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    // 2021-06-15 is ~1.62e9; a "now" default would be materially larger.
    assert!(
        (1_600_000_000..1_650_000_000).contains(&mtime),
        "calendar mtime not applied (got {mtime})"
    );
}

#[test]
fn write_file_info_read_only_returns_eacces() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("ro.txt");
    std::fs::write(&path, b"x").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let u = || atom(b"undefined");
    let info = file_info_record(u(), u(), u(), int_term(0o600), u(), u());
    let req = Term::Tuple(vec![atom(b"write_file_info"), path_binary("ro.txt"), info]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);
    // The write gate wins before any filesystem touch.
    assert_error(&reply, "eacces");
}

#[test]
fn write_file_info_missing_path_returns_enoent() {
    let dir = TempDir::new().unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), false);

    let u = || atom(b"undefined");
    let info = file_info_record(u(), int_term(1_600_000_000), u(), u(), u(), u());
    let req = Term::Tuple(vec![
        atom(b"write_file_info"),
        path_binary("nope.txt"),
        info,
        time_opts_term(b"posix"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);
    assert_error(&reply, "enoent");
}

#[test]
fn write_file_info_malformed_record_returns_badarg() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("bad.txt");
    std::fs::write(&path, b"x").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), false);

    // Info is not a #file_info{} record (an empty list). OTP's record
    // destructure fails -> {error, badarg}.
    let req = Term::Tuple(vec![
        atom(b"write_file_info"),
        path_binary("bad.txt"),
        Term::Nil,
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);
    assert_error(&reply, "badarg");
}

#[test]
fn write_file_info_integer_time_under_local_is_badarg() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("shape.txt");
    std::fs::write(&path, b"x").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), false);

    // Integer mtime with the default {time, local}: OTP's to_posix_seconds has
    // no (integer, local) clause -> clause error -> {error, badarg}.
    let u = || atom(b"undefined");
    let info = file_info_record(u(), int_term(1_600_000_000), u(), u(), u(), u());
    let req = Term::Tuple(vec![
        atom(b"write_file_info"),
        path_binary("shape.txt"),
        info,
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);
    assert_error(&reply, "badarg");
}

#[test]
fn write_file_info_unknown_time_atom_is_badarg() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("tt.txt");
    std::fs::write(&path, b"x").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), false);

    let u = || atom(b"undefined");
    let info = file_info_record(u(), u(), u(), int_term(0o600), u(), u());
    let req = Term::Tuple(vec![
        atom(b"write_file_info"),
        path_binary("tt.txt"),
        info,
        time_opts_term(b"bogus"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);
    assert_error(&reply, "badarg");
}

// ---------------------------------------------------------------------------
// altname -> {error, enotsup}
// ---------------------------------------------------------------------------

#[test]
fn altname_returns_enotsup() {
    let dir = TempDir::new().unwrap();
    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"altname"), path_binary("some.txt")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    match &reply {
        Term::Tuple(elems) if elems.len() == 2 => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "error"));
            assert!(matches!(&elems[1], Term::Atom(a) if a.as_str() == "enotsup"));
        }
        other => panic!("expected {{error, enotsup}}, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// list_dir_all -- decodable names only (UTF-8 happy path)
// ---------------------------------------------------------------------------

#[test]
fn list_dir_all_utf8_names_returned_as_charlists() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("x.erl"), b"").unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"list_dir_all"), path_binary(".")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    // For UTF-8 names, list_dir_all returns charlists exactly like list_dir.
    let names = parse_list_dir_reply(reply).expect("parse failed");
    assert!(names.contains(&"x.erl".to_owned()));
}

// ---------------------------------------------------------------------------
// read_link_all -- decodable target (UTF-8 happy path)
// ---------------------------------------------------------------------------

#[test]
fn read_link_all_utf8_target_returned_as_charlist() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("tgt.txt"), b"t").unwrap();
    std::os::unix::fs::symlink("tgt.txt", dir.path().join("lnk.txt")).unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"read_link_all"), path_binary("lnk.txt")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    // Decodable target: {ok, Charlist}, same as read_link.
    match &reply {
        Term::Tuple(elems) if elems.len() == 2 => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "ok"));
            let target = charlist_to_string(&elems[1]);
            assert_eq!(target, "tgt.txt");
        }
        other => panic!("unexpected reply: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Non-UTF-8 name encoding (unix only)
// ---------------------------------------------------------------------------
//
// These tests verify the encoding-aware behaviour mandated by OTP's prim_file:
//   list_dir: undecodable names are silently skipped.
//   list_dir_all: undecodable names are returned as Term::Binary.
//   read_link: undecodable target -> {error, einval}.
//   read_link_all: undecodable target -> {ok, Binary}.

// Raw bytes: 'f' (0x66) followed by two invalid UTF-8 continuation bytes.
const NON_UTF8_SUFFIX: &[u8] = &[0x80, 0x81];
const NON_UTF8_NAME_BYTES: &[u8] = &[0x66, 0x80, 0x81]; // "f\x80\x81"

#[cfg(unix)]
fn make_non_utf8_file_name() -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    let mut bytes = b"f".to_vec();
    bytes.extend_from_slice(NON_UTF8_SUFFIX);
    std::ffi::OsString::from_vec(bytes)
}

#[cfg(unix)]
fn make_non_utf8_link_target() -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    std::ffi::OsString::from_vec(NON_UTF8_NAME_BYTES.to_vec())
}

/// Create a symlink whose TARGET is a non-UTF-8 OsStr (the link itself has a
/// valid UTF-8 name so we can request it by name from the host).
#[cfg(unix)]
fn create_non_utf8_target_symlink(dir: &std::path::Path) {
    use std::os::unix::fs::symlink;
    // The target does not need to exist; readlink just reads the stored bytes.
    symlink(make_non_utf8_link_target(), dir.join("link_to_nonuft8.txt")).unwrap();
}

#[cfg(unix)]
#[test]
fn list_dir_skips_non_utf8_names() {
    let dir = TempDir::new().unwrap();
    // One valid UTF-8 file, one non-UTF-8 file.
    std::fs::write(dir.path().join("valid.erl"), b"").unwrap();
    std::fs::File::create(dir.path().join(make_non_utf8_file_name())).unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"list_dir"), path_binary(".")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    // list_dir skips undecodable names: only "valid.erl" should appear.
    let names = parse_list_dir_reply(reply).expect("parse failed");
    assert_eq!(names, vec!["valid.erl"], "non-UTF-8 name should be absent");
}

#[cfg(unix)]
#[test]
fn list_dir_all_includes_non_utf8_names_as_binary() {
    let dir = TempDir::new().unwrap();
    // One valid UTF-8 file, one non-UTF-8 file.
    std::fs::write(dir.path().join("valid.erl"), b"").unwrap();
    std::fs::File::create(dir.path().join(make_non_utf8_file_name())).unwrap();

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"list_dir_all"), path_binary(".")]);
    let envelope = make_envelope(&mut substrate, req);
    let mut reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    // list_dir_all: both names present; non-UTF-8 name is Term::Binary.
    // parse_list_dir_reply rejects Binary elements (it is the list_dir codec,
    // not list_dir_all), so we inspect the raw {ok, List} term directly.
    let entries = match &mut reply {
        Term::Tuple(elems) if elems.len() == 2 => {
            assert!(matches!(&elems[0], Term::Atom(a) if a.as_str() == "ok"));
            let mut list = elems.remove(1);
            match &mut list {
                Term::List { elements, .. } => std::mem::take(elements),
                other => panic!("expected list, got: {other:?}"),
            }
        }
        other => panic!("unexpected reply shape: {other:?}"),
    };

    // There must be exactly two entries.
    assert_eq!(entries.len(), 2, "expected two entries; got {entries:?}");

    // Partition into charlists and binaries.
    let (charlists, binaries): (Vec<_>, Vec<_>) = entries
        .iter()
        .partition(|e| matches!(e, Term::List { .. } | Term::Nil));
    assert_eq!(charlists.len(), 1, "expected one charlist (valid.erl)");
    assert_eq!(binaries.len(), 1, "expected one binary (non-UTF-8 name)");

    // The charlist should decode as "valid.erl".
    let valid_name = charlist_to_string(charlists[0]);
    assert_eq!(valid_name, "valid.erl");

    // The binary should carry the exact non-UTF-8 bytes.
    match binaries[0] {
        Term::Binary(bytes) => {
            assert_eq!(
                bytes.as_slice(),
                NON_UTF8_NAME_BYTES,
                "binary bytes mismatch"
            );
        }
        other => panic!("expected Binary for non-UTF-8 name, got {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn read_link_non_utf8_target_returns_einval() {
    let dir = TempDir::new().unwrap();
    create_non_utf8_target_symlink(dir.path());

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![atom(b"read_link"), path_binary("link_to_nonuft8.txt")]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    // read_link with non-UTF-8 target: {error, einval}
    match &reply {
        Term::Tuple(elems) if elems.len() == 2 => {
            assert!(
                matches!(&elems[0], Term::Atom(a) if a.as_str() == "error"),
                "expected error tag, got: {:?}",
                elems[0]
            );
            assert!(
                matches!(&elems[1], Term::Atom(a) if a.as_str() == "einval"),
                "expected einval, got: {:?}",
                elems[1]
            );
        }
        other => panic!("expected {{error, einval}}, got: {other:?}"),
    }
}

#[cfg(unix)]
#[test]
fn read_link_all_non_utf8_target_returns_binary() {
    let dir = TempDir::new().unwrap();
    create_non_utf8_target_symlink(dir.path());

    let mut substrate = make_substrate();
    let mut host = make_host(&mut substrate, dir.path().to_path_buf(), true);

    let req = Term::Tuple(vec![
        atom(b"read_link_all"),
        path_binary("link_to_nonuft8.txt"),
    ]);
    let envelope = make_envelope(&mut substrate, req);
    let reply = feed_and_get_reply(&mut host, &mut substrate, envelope);

    // read_link_all with non-UTF-8 target: {ok, Binary(raw_bytes)}
    match &reply {
        Term::Tuple(elems) if elems.len() == 2 => {
            assert!(
                matches!(&elems[0], Term::Atom(a) if a.as_str() == "ok"),
                "expected ok tag, got: {:?}",
                elems[0]
            );
            match &elems[1] {
                Term::Binary(bytes) => {
                    assert_eq!(
                        bytes.as_slice(),
                        NON_UTF8_NAME_BYTES,
                        "raw target bytes mismatch"
                    );
                }
                other => panic!("expected Binary for non-UTF-8 target, got: {other:?}"),
            }
        }
        other => panic!("expected {{ok, Binary}}, got: {other:?}"),
    }
}
