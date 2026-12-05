//! `RELEASES` registry reader / writer tests.
//!
//! The spine is `tests/fixtures/RELEASES`: release records hand-authored in
//! `tests/fixtures/gen_releases.escript`, written through real OTP with
//! `release_handler`'s exact `do_write_release/3` `io:format` spec (capture
//! toolchain attribution in `tests/fixtures/README.md`).
//!
//! The correctness bar for a `file:consult/1` term file is *term equality*,
//! not byte equality: we assert the OTP fixture parses to the expected typed
//! value, that our writer's output re-parses to the same typed value, and that
//! read -> write -> read is a fixed point. We never assert our writer produces
//! byte-identical output to OTP's `~tp` formatter -- that is explicitly not the
//! contract (`src/registry.rs`).

use std::path::Path;

use erly_release::{
    LibEntry, ReleaseEntry, ReleaseError, ReleaseStatus, ensure_releases, parse_releases,
    print_releases, read_releases, write_releases, write_releases_atomic,
};

const FIXTURE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures");

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(Path::new(FIXTURE_DIR).join(name))
        .unwrap_or_else(|e| panic!("read fixture {name}: {e}"))
}

/// The two entries the OTP-produced `RELEASES` fixture holds.
fn expected_entries() -> Vec<ReleaseEntry> {
    let lib = |name: &str, vsn: &str, dir: &str| LibEntry {
        lib: erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap(),
        vsn: vsn.into(),
        dir: dir.into(),
    };
    vec![
        ReleaseEntry {
            name: "my_app".into(),
            vsn: "1.0.0".into(),
            erts_vsn: "14.0".into(),
            libs: vec![
                lib("kernel", "9.0", "lib/kernel-9.0"),
                lib("stdlib", "5.0", "lib/stdlib-5.0"),
                lib("my_app", "1.0.0", "lib/my_app-1.0.0"),
            ],
            status: ReleaseStatus::Permanent,
        },
        ReleaseEntry {
            name: "my_app".into(),
            vsn: "1.1.0".into(),
            erts_vsn: "14.0".into(),
            libs: vec![
                lib("kernel", "9.0", "lib/kernel-9.0"),
                lib("stdlib", "5.0", "lib/stdlib-5.0"),
                lib("my_app", "1.1.0", "lib/my_app-1.1.0"),
            ],
            status: ReleaseStatus::Unpacked,
        },
    ]
}

#[test]
fn parses_real_otp_fixture() {
    let entries = parse_releases(&fixture("RELEASES")).expect("OTP RELEASES parses");
    assert_eq!(entries, expected_entries());
}

#[test]
fn parses_empty_registry() {
    // do_ensure_RELEASES/1 writes the literal "[]. " for a missing file.
    let entries = parse_releases(&fixture("RELEASES_empty")).expect("empty registry parses");
    assert!(entries.is_empty());
}

#[test]
fn writer_output_reparses_to_same_typed_value() {
    // Term-equality round-trip: typed -> bytes -> typed is the identity.
    let entries = expected_entries();
    let bytes = print_releases(&entries);
    let reparsed = parse_releases(bytes.as_bytes()).expect("our own output parses");
    assert_eq!(reparsed, entries);
}

#[test]
fn read_write_read_is_a_fixed_point_against_otp_bytes() {
    // Start from the real OTP file, write it with our writer, read it back:
    // the typed value is unchanged. This is the read -> write -> read fixed
    // point that proves we did not lose or mangle any field that OTP produced.
    let from_otp = parse_releases(&fixture("RELEASES")).expect("OTP parse");
    let our_bytes = print_releases(&from_otp);
    let round_tripped = parse_releases(our_bytes.as_bytes()).expect("our reparse");
    assert_eq!(round_tripped, from_otp);
}

#[test]
fn writer_preamble_matches_otp_shape() {
    // We do not pin byte-for-byte ~tp formatting, but we reproduce the
    // framing OTP's writer emits: the leading `%% coding: utf-8` comment
    // and the period-terminated term. That is a writer convention, not a
    // universal input requirement: the reader also accepts registries
    // without the coding comment (see `parses_empty_registry`).
    let bytes = print_releases(&expected_entries());
    assert!(
        bytes.starts_with("%% coding: utf-8\n"),
        "missing OTP coding comment preamble, got: {:?}",
        &bytes[..bytes.len().min(40)]
    );
    assert!(
        bytes.trim_end().ends_with('.'),
        "term must be period-terminated"
    );
}

#[test]
fn empty_entries_writer_round_trips() {
    let bytes = print_releases(&[]);
    let reparsed = parse_releases(bytes.as_bytes()).expect("empty list parses");
    assert!(reparsed.is_empty());
    // The empty registry uses the canonical empty-list term (`[]` = Nil),
    // matching `libs_to_term`'s empty form.
    assert_eq!(
        erly_release::releases_to_term(&[]),
        erly_etf::Term::Nil,
        "empty registry must be Term::Nil"
    );
}

#[test]
fn rejects_non_list_term() {
    let err = parse_releases(b"{release, \"x\", \"1\", \"14\", [], permanent}.").unwrap_err();
    assert!(
        matches!(err, ReleaseError::ReleasesMalformed { .. }),
        "expected ReleasesMalformed for a bare tuple, got {err:?}"
    );
}

#[test]
fn rejects_wrong_arity_release_tuple() {
    // 5-tuple (missing erts_vsn) instead of the required 6.
    let err = parse_releases(b"[{release, \"x\", \"1\", [], permanent}].").unwrap_err();
    match err {
        ReleaseError::ReleasesMalformed { detail } => {
            assert!(detail.contains("6-element"), "detail: {detail}");
        }
        other => panic!("expected ReleasesMalformed, got {other:?}"),
    }
}

#[test]
fn rejects_unknown_status_atom() {
    let err = parse_releases(b"[{release, \"x\", \"1\", \"14\", [], bogus}].").unwrap_err();
    match err {
        ReleaseError::ReleasesMalformed { detail } => {
            assert!(detail.contains("status"), "detail: {detail}");
        }
        other => panic!("expected ReleasesMalformed, got {other:?}"),
    }
}

#[test]
fn rejects_non_string_name_with_leaf_shape() {
    // Field role and the failing leaf's actual shape are both carried.
    let err = parse_releases(b"[{release, name, \"1\", \"14\", [], permanent}].").unwrap_err();
    match err {
        ReleaseError::ReleasesMalformed { detail } => {
            assert!(
                detail.contains("name (element 2) must be a string"),
                "field role carried: {detail}"
            );
            assert!(
                detail.contains("atom `name`"),
                "leaf shape carried: {detail}"
            );
        }
        other => panic!("expected ReleasesMalformed, got {other:?}"),
    }
}

#[test]
fn rejects_garbage_bytes_as_source_decode() {
    let err = parse_releases(b"this is not an erlang term @@@").unwrap_err();
    assert!(
        matches!(err, ReleaseError::ReleasesSourceDecode { .. }),
        "expected ReleasesSourceDecode, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// std::fs edge
// ---------------------------------------------------------------------------

/// A scratch directory under the crate's target dir, removed on drop. We avoid
/// /tmp (tmpfs) per the worktree convention and to keep the test hermetic.
struct ScratchDir(std::path::PathBuf);

impl ScratchDir {
    fn new(tag: &str) -> ScratchDir {
        let base = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!(
            "erly-release-registry-{}-{}",
            tag,
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).expect("create scratch dir");
        ScratchDir(base)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn read_releases_reads_a_written_file() {
    let dir = ScratchDir::new("rw");
    let path = dir.path().join("RELEASES");
    let entries = expected_entries();
    write_releases(&path, &entries).expect("write");
    let read_back = read_releases(&path).expect("read");
    assert_eq!(read_back, entries);
}

#[test]
fn read_releases_surfaces_missing_file_as_io_not_found() {
    let dir = ScratchDir::new("missing");
    let path = dir.path().join("RELEASES");
    let err = read_releases(&path).unwrap_err();
    let msg = err.to_string();
    match err {
        ReleaseError::Io { source, .. } => {
            assert_eq!(source.kind(), std::io::ErrorKind::NotFound);
        }
        other => panic!("expected Io NotFound, got {other:?}"),
    }
    assert!(
        msg.contains("read") && msg.contains(path.to_string_lossy().as_ref()),
        "Io error must name the failed operation and the target path, got: {msg}"
    );
}

#[test]
fn ensure_releases_creates_empty_then_is_idempotent() {
    let dir = ScratchDir::new("ensure");
    let path = dir.path().join("RELEASES");

    let created = ensure_releases(&path).expect("ensure create");
    assert!(created, "first ensure should create the file");
    // Byte-identical to do_ensure_RELEASES/1's "[]. ".
    assert_eq!(std::fs::read(&path).unwrap(), b"[]. ");
    assert!(read_releases(&path).expect("read empty").is_empty());

    // Seed the committed nonempty registry so idempotence is proven against
    // bytes `ensure_releases` did not write: a call that rewrote "[]. " and
    // reported false would fail this comparison.
    let committed = fixture("RELEASES");
    std::fs::write(&path, &committed).expect("seed nonempty registry");

    let created_again = ensure_releases(&path).expect("ensure idempotent");
    assert!(!created_again, "second ensure must not overwrite");
    // The pre-existing content must be preserved byte-for-byte.
    assert_eq!(
        std::fs::read(&path).unwrap(),
        committed,
        "second ensure must leave the existing registry untouched"
    );
}

#[cfg(unix)]
#[test]
fn ensure_does_not_follow_an_existing_dangling_symlink() {
    let dir = ScratchDir::new("ensure-symlink");
    let path = dir.path().join("RELEASES");
    let absent = dir.path().join("absent");
    std::os::unix::fs::symlink(&absent, &path).unwrap();
    assert!(!ensure_releases(&path).unwrap());
    assert!(!absent.exists());
}

#[test]
fn atomic_write_commits_and_leaves_no_temp_files() {
    let dir = ScratchDir::new("atomic");
    let entries = expected_entries();

    write_releases_atomic(dir.path(), &entries).expect("atomic write (no prior file)");
    assert_eq!(
        read_releases(&dir.path().join("RELEASES")).unwrap(),
        entries
    );
    assert!(
        !dir.path().join("RELEASES.backup").exists(),
        "backup must be removed"
    );
    assert!(
        !dir.path().join("RELEASES.change").exists(),
        "change must be removed"
    );
}

#[test]
fn atomic_write_over_existing_replaces_content() {
    let dir = ScratchDir::new("atomic-over");
    // First write: the full two-entry set.
    write_releases_atomic(dir.path(), &expected_entries()).expect("first atomic write");

    // Second write: a single permanent release (simulating make_permanent
    // collapsing the registry).
    let collapsed = vec![expected_entries().remove(0)];
    write_releases_atomic(dir.path(), &collapsed).expect("second atomic write");

    let read_back = read_releases(&dir.path().join("RELEASES")).unwrap();
    assert_eq!(read_back, collapsed);
    assert!(!dir.path().join("RELEASES.backup").exists());
    assert!(!dir.path().join("RELEASES.change").exists());
}

#[test]
fn atomic_write_preserves_files_it_does_not_own() {
    let dir = ScratchDir::new("atomic-stale-change");
    write_releases_atomic(dir.path(), &expected_entries()).expect("first atomic write");

    let other_paths = ["RELEASES.change", "RELEASES.backup"].map(|name| dir.path().join(name));
    for path in &other_paths {
        std::fs::write(path, b"another writer's data").unwrap();
    }

    let collapsed = vec![expected_entries().remove(0)];
    write_releases_atomic(dir.path(), &collapsed).expect("second atomic write");

    assert_eq!(
        read_releases(&dir.path().join("RELEASES")).unwrap(),
        collapsed,
        "stale .change bytes must not survive the commit"
    );
    for path in &other_paths {
        assert_eq!(std::fs::read(path).unwrap(), b"another writer's data");
    }
}

#[test]
fn failed_atomic_commit_removes_only_its_staging_file() {
    let dir = ScratchDir::new("atomic-commit-fail");
    let destination = dir.path().join("RELEASES");
    std::fs::create_dir(&destination).unwrap();
    let owned_by_other = destination.join("keep");
    std::fs::write(&owned_by_other, b"original").unwrap();
    let other_paths = ["RELEASES.backup", "RELEASES.change"].map(|name| dir.path().join(name));
    for path in &other_paths {
        std::fs::write(path, b"another writer's data").unwrap();
    }

    write_releases_atomic(dir.path(), &expected_entries()).unwrap_err();

    assert_eq!(std::fs::read(&owned_by_other).unwrap(), b"original");
    for path in &other_paths {
        assert_eq!(std::fs::read(path).unwrap(), b"another writer's data");
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn concurrent_registry_writers_publish_whole_registries() {
    let dir = ScratchDir::new("atomic-concurrent");
    let full = expected_entries();
    let collapsed = &full[..1];
    let barrier = std::sync::Barrier::new(8);
    std::thread::scope(|scope| {
        for n in 0..8 {
            let entries = if n % 2 == 0 {
                full.as_slice()
            } else {
                collapsed
            };
            let dir = dir.path();
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                write_releases_atomic(dir, entries).unwrap();
            });
        }
    });
    let entries = read_releases(&dir.path().join("RELEASES")).unwrap();
    assert!(entries == full || entries == collapsed);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}
