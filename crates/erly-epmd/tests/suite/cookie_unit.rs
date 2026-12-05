//! Unit tests for `erly_epmd::cookie`.
//!
//! Permission tests are Unix-only; they are gated with `#[cfg(unix)]`.
//! All file I/O uses temp files created at runtime so that git mode
//! preservation is not a factor.

use std::io::Write as _;

use erly_epmd::cookie::{CookieError, create_at_path, read_from_path};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Write `content` to a new temp file and return the `NamedTempFile`.
fn write_temp(content: &[u8]) -> tempfile::NamedTempFile {
    let mut f = tempfile::NamedTempFile::new().expect("create temp file");
    f.write_all(content).expect("write temp file");
    f
}

/// Write `content` and set mode, returning the `NamedTempFile`.
#[cfg(unix)]
fn write_temp_with_mode(content: &[u8], mode: u32) -> tempfile::NamedTempFile {
    use std::os::unix::fs::PermissionsExt;
    let f = write_temp(content);
    std::fs::set_permissions(f.path(), std::fs::Permissions::from_mode(mode))
        .expect("set permissions");
    f
}

fn atom_value(cookie: &erly_epmd::cookie::Cookie) -> &str {
    cookie.as_atom().as_str()
}

// ---------------------------------------------------------------------------
// Content validation tests
// ---------------------------------------------------------------------------

#[test]
fn read_minimal_valid_cookie() {
    #[cfg(unix)]
    let f = write_temp_with_mode(b"abc", 0o600);
    #[cfg(not(unix))]
    let f = write_temp(b"abc");

    let cookie = read_from_path(f.path()).expect("should succeed");
    assert_eq!(atom_value(&cookie), "abc");
}

#[test]
fn read_with_trailing_newline() {
    #[cfg(unix)]
    let f = write_temp_with_mode(b"abc\n", 0o600);
    #[cfg(not(unix))]
    let f = write_temp(b"abc\n");

    let cookie = read_from_path(f.path()).expect("should succeed");
    assert_eq!(atom_value(&cookie), "abc");
}

#[test]
fn read_with_trailing_crlf() {
    #[cfg(unix)]
    let f = write_temp_with_mode(b"abc\r\n", 0o600);
    #[cfg(not(unix))]
    let f = write_temp(b"abc\r\n");

    let cookie = read_from_path(f.path()).expect("should succeed");
    assert_eq!(atom_value(&cookie), "abc");
}

/// Space (0x20) is a body character per OTP; `"abc "` accumulates it
/// as part of the body. To exercise check_cookie1's space arm, the
/// input must contain a non-body byte (e.g. newline) first.
#[test]
fn read_with_trailing_newline_then_space() {
    #[cfg(unix)]
    let f = write_temp_with_mode(b"abc\n ", 0o600);
    #[cfg(not(unix))]
    let f = write_temp(b"abc\n ");

    let cookie = read_from_path(f.path()).expect("should succeed");
    assert_eq!(atom_value(&cookie), "abc");
}

/// Space is a body character; "abc " has atom value "abc " (with trailing space).
#[test]
fn read_space_is_body_char() {
    #[cfg(unix)]
    let f = write_temp_with_mode(b"abc ", 0o600);
    #[cfg(not(unix))]
    let f = write_temp(b"abc ");

    let cookie = read_from_path(f.path()).expect("should succeed");
    assert_eq!(atom_value(&cookie), "abc ");
}

#[test]
fn read_minimal_alphabet() {
    #[cfg(unix)]
    let f = write_temp_with_mode(b"abcdef", 0o600);
    #[cfg(not(unix))]
    let f = write_temp(b"abcdef");

    let cookie = read_from_path(f.path()).expect("should succeed");
    assert_eq!(atom_value(&cookie), "abcdef");
}

#[test]
fn read_empty_cookie() {
    #[cfg(unix)]
    let f = write_temp_with_mode(b"", 0o600);
    #[cfg(not(unix))]
    let f = write_temp(b"");

    let err = read_from_path(f.path()).expect_err("should fail");
    assert!(
        matches!(err, CookieError::EmptyCookie),
        "expected EmptyCookie, got {err:?}"
    );
}

#[test]
fn read_only_whitespace() {
    #[cfg(unix)]
    let f = write_temp_with_mode(b"\n\r", 0o600);
    #[cfg(not(unix))]
    let f = write_temp(b"\n\r");

    let err = read_from_path(f.path()).expect_err("should fail");
    assert!(
        matches!(err, CookieError::EmptyCookie),
        "expected EmptyCookie, got {err:?}"
    );
}

#[test]
fn read_bad_character() {
    // 0x01 is a non-printable, non-whitespace byte mid-body.
    #[cfg(unix)]
    let f = write_temp_with_mode(b"abc\x01def", 0o600);
    #[cfg(not(unix))]
    let f = write_temp(b"abc\x01def");

    let err = read_from_path(f.path()).expect_err("should fail");
    assert!(
        matches!(
            err,
            CookieError::BadCharacter {
                byte: 0x01,
                position: 3
            }
        ),
        "expected BadCharacter {{byte:0x01, position:3}}, got {err:?}"
    );
}

/// A printable byte that arrives after the trailing-whitespace run began is
/// still a `BadCharacter` (OTP's `check_cookie1`), so the diagnostic says
/// "invalid byte", not "non-printable byte".
#[test]
fn read_printable_after_trailing_newline_is_bad_character() {
    // 'X' (0x58) is printable, but it follows the trailing '\n'.
    #[cfg(unix)]
    let f = write_temp_with_mode(b"abc\nX", 0o600);
    #[cfg(not(unix))]
    let f = write_temp(b"abc\nX");

    let err = read_from_path(f.path()).expect_err("should fail");
    assert!(
        matches!(
            err,
            CookieError::BadCharacter {
                byte: 0x58,
                position: 4
            }
        ),
        "expected BadCharacter {{byte:0x58, position:4}}, got {err:?}"
    );
    assert_eq!(
        err.to_string(),
        "cookie file contains invalid byte 0x58 at position 4",
        "the diagnostic must name the byte and position"
    );
}

#[test]
fn read_high_bit_byte() {
    #[cfg(unix)]
    let f = write_temp_with_mode(b"abc\xFFdef", 0o600);
    #[cfg(not(unix))]
    let f = write_temp(b"abc\xFFdef");

    let err = read_from_path(f.path()).expect_err("should fail");
    assert!(
        matches!(
            err,
            CookieError::BadCharacter {
                byte: 0xFF,
                position: 3
            }
        ),
        "expected BadCharacter {{byte:0xFF, position:3}}, got {err:?}"
    );
}

/// Boundary printable-ASCII characters: space (0x20) and tilde (0x7E).
#[test]
fn read_boundary_chars() {
    #[cfg(unix)]
    let f = write_temp_with_mode(b" ~", 0o600);
    #[cfg(not(unix))]
    let f = write_temp(b" ~");

    let cookie = read_from_path(f.path()).expect("should succeed");
    assert_eq!(atom_value(&cookie), " ~");
}

#[test]
fn read_nonexistent_file() {
    // An absent child of a fixture-owned directory, so the test does not
    // depend on anything outside its own scratch space.
    let dir = tempfile::tempdir().expect("create temp dir");
    let path = dir.path().join("this_file_does_not_exist");
    let err = read_from_path(&path).expect_err("should fail");
    assert!(
        matches!(err, CookieError::NotFound),
        "expected NotFound, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Permission tests (Unix only)
// ---------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn read_mode_0o600_accepted() {
    let f = write_temp_with_mode(b"thecookie", 0o600);
    assert!(read_from_path(f.path()).is_ok());
}

#[cfg(unix)]
#[test]
fn read_mode_0o400_accepted() {
    let f = write_temp_with_mode(b"thecookie", 0o400);
    assert!(read_from_path(f.path()).is_ok());
}

#[cfg(unix)]
#[test]
fn read_mode_0o644_rejected() {
    let f = write_temp_with_mode(b"thecookie", 0o644);
    let err = read_from_path(f.path()).expect_err("should fail on 0o644");
    assert!(
        matches!(err, CookieError::BadPermissions { .. }),
        "expected BadPermissions, got {err:?}"
    );
    if let CookieError::BadPermissions { mode } = err {
        assert_eq!(mode & 0o077, 0o044, "group+other bits should be 0o044");
    }
}

#[cfg(unix)]
#[test]
fn read_mode_with_group_bit_rejected() {
    // 0o410: owner read + group execute.
    let f = write_temp_with_mode(b"thecookie", 0o410);
    let err = read_from_path(f.path()).expect_err("should fail on 0o410");
    assert!(
        matches!(err, CookieError::BadPermissions { .. }),
        "expected BadPermissions, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Coverage for error variants the happy-path tests don't exercise.
// ---------------------------------------------------------------------------

#[test]
fn read_directory_path_is_not_regular_file() {
    use erly_epmd::cookie::FileKind;
    // Pass a directory path; expect NotRegularFile { kind: Directory }.
    let dir = tempfile::tempdir().expect("create temp dir");
    let err = read_from_path(dir.path()).expect_err("directory should be rejected");
    assert!(
        matches!(
            err,
            CookieError::NotRegularFile {
                kind: FileKind::Directory
            }
        ),
        "expected NotRegularFile{{Directory}}, got {err:?}"
    );
}

#[cfg(unix)]
#[test]
fn read_symlink_to_valid_cookie_accepted() {
    // OTP follows symlinks (file:raw_read_file_info is stat, not lstat);
    // check_attributes only sees the target type. A symlink pointing at a
    // regular file with owner-only permissions must succeed.
    let target = write_temp_with_mode(b"cookieval", 0o600);
    let link_dir = tempfile::tempdir().expect("create temp dir");
    let link_path = link_dir.path().join("link.cookie");
    std::os::unix::fs::symlink(target.path(), &link_path).expect("create symlink");
    let cookie = read_from_path(&link_path).expect("symlink to valid cookie should be accepted");
    assert_eq!(
        cookie.as_atom().as_str(),
        "cookieval",
        "cookie value should be read through symlink"
    );
}

#[cfg(unix)]
#[test]
fn read_symlink_to_directory_rejected_as_not_regular_file() {
    use erly_epmd::cookie::FileKind;
    // A symlink pointing at a directory is still not a regular file;
    // the target-type check (via stat) must reject it as Directory.
    let target_dir = tempfile::tempdir().expect("create temp dir");
    let link_dir = tempfile::tempdir().expect("create link dir");
    let link_path = link_dir.path().join("link_to_dir");
    std::os::unix::fs::symlink(target_dir.path(), &link_path).expect("create symlink");
    let err = read_from_path(&link_path).expect_err("symlink to dir should be rejected");
    assert!(
        matches!(
            err,
            CookieError::NotRegularFile {
                kind: FileKind::Directory
            }
        ),
        "expected NotRegularFile{{Directory}}, got {err:?}"
    );
}

#[test]
fn read_atom_construction_failure_on_overlong_body() {
    // Atom has a 255-character cap (erly_symbols::Atom::from_utf8). A
    // body of 300 printable-ASCII bytes validates per OTP rules but
    // fails Atom construction.
    let long_body = vec![b'a'; 300];
    #[cfg(unix)]
    let f = write_temp_with_mode(&long_body, 0o600);
    #[cfg(not(unix))]
    let f = write_temp(&long_body);
    let err = read_from_path(f.path()).expect_err("overlong body should be rejected");
    assert!(
        matches!(err, CookieError::AtomConstruction { .. }),
        "expected AtomConstruction, got {err:?}"
    );
}

// ---------------------------------------------------------------------------
// Secret redaction (Debug / Display)
// ---------------------------------------------------------------------------

/// The cookie value is an authentication secret: neither `Display` nor
/// `Debug` may render it. The wrapped atom's own `Debug` prints its
/// full string, so `Cookie`'s `Debug` must not forward to it.
#[test]
fn debug_and_display_redact_the_cookie_value() {
    #[cfg(unix)]
    let f = write_temp_with_mode(b"TOPSECRETCOOKIE", 0o600);
    #[cfg(not(unix))]
    let f = write_temp(b"TOPSECRETCOOKIE");

    let cookie = read_from_path(f.path()).expect("read should succeed");
    assert_eq!(
        format!("{cookie:?}"),
        "Cookie(<redacted>)",
        "Debug must redact the secret"
    );
    assert_eq!(
        format!("{cookie}"),
        "Cookie(<redacted>)",
        "Display must redact the secret"
    );
    // The value stays reachable for the distribution layer.
    assert_eq!(atom_value(&cookie), "TOPSECRETCOOKIE");
}

/// A FIFO at the cookie path must be rejected as `NotRegularFile` by
/// the pre-open stat: `File::open` on a FIFO blocks until a writer
/// appears, which would hang discovery and `ensure` at startup. The
/// read runs on a helper thread and the test bounds it, so a
/// regression fails instead of hanging.
#[cfg(unix)]
#[test]
fn fifo_at_cookie_path_is_rejected_without_hanging() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let path = dir.path().join(".erlang.cookie");
    nix::unistd::mkfifo(&path, nix::sys::stat::Mode::from_bits_truncate(0o600))
        .expect("create fifo");

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(read_from_path(&path));
    });
    let result = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("read_from_path must not hang on a FIFO");
    match result {
        Err(CookieError::NotRegularFile {
            kind: erly_epmd::cookie::FileKind::Fifo,
        }) => {}
        other => panic!("expected NotRegularFile{{Fifo}}, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Cookie creation tests
// ---------------------------------------------------------------------------

#[test]
fn create_at_path_writes_valid_cookie() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let path = dir.path().join(".erlang.cookie");
    let cookie = create_at_path(&path).expect("create_at_path should succeed");
    let value = atom_value(&cookie);
    // OTP's alphabet: 20 uppercase ASCII letters. The failure message
    // reports only the invariant, never the generated secret itself.
    assert_eq!(value.len(), 20, "cookie should be 20 characters");
    assert!(
        value.chars().all(|c| c.is_ascii_uppercase()),
        "cookie should be uppercase ASCII only"
    );
}

#[test]
fn create_at_path_file_is_readable_after_create() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let path = dir.path().join(".erlang.cookie");
    let created = create_at_path(&path).expect("create_at_path should succeed");
    // The created file must round-trip through read_from_path: the value
    // read back equals the value created (Cookie's Debug is redacted, so
    // an equality failure never prints either secret).
    let cookie = read_from_path(&path).expect("read_from_path after create should succeed");
    assert_eq!(
        created, cookie,
        "read_from_path must return the created cookie"
    );
    assert_eq!(atom_value(&cookie).len(), 20);
}

#[test]
fn create_at_path_creates_missing_parent_directories() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let parent = dir.path().join("config").join("erlang");
    let path = parent.join(".erlang.cookie");

    assert!(!parent.exists(), "nested parent should start absent");
    let cookie = create_at_path(&path).expect("create cookie under missing parents");

    assert!(
        parent.is_dir(),
        "missing parent directories should be created"
    );
    let read_back = read_from_path(&path).expect("read nested cookie");
    assert_eq!(cookie, read_back);
}

#[cfg(unix)]
#[test]
fn create_at_path_sets_mode_0o400() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().expect("create temp dir");
    let path = dir.path().join(".erlang.cookie");
    create_at_path(&path).expect("create_at_path should succeed");
    let meta = std::fs::metadata(&path).expect("stat");
    // 0o100400: regular file + owner-read-only.
    assert_eq!(
        meta.permissions().mode() & 0o777,
        0o400,
        "created cookie file should have mode 0o400"
    );
}

/// Two consecutive create_at_path calls produce different cookies (with
/// overwhelming probability for a CSPRNG over a 26^20 space).
#[test]
fn create_at_path_produces_different_cookies_each_call() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let p1 = dir.path().join("cookie1");
    let p2 = dir.path().join("cookie2");
    let c1 = create_at_path(&p1).expect("first create");
    let c2 = create_at_path(&p2).expect("second create");
    // In the (astronomically unlikely) event they collide, the test is a
    // false failure; accept it rather than making this deterministic.
    // Compare the handles directly so a failure prints redacted Debug,
    // never the cookie bytes.
    assert_ne!(c1, c2, "two CSPRNG-generated cookies should differ");
}

// ---------------------------------------------------------------------------
// read_from_path_ignore_perms tests (Unix only for permission variants)
// ---------------------------------------------------------------------------

/// A mode-0644 file that fails `read_from_path` succeeds with
/// `read_from_path_ignore_perms`.
#[cfg(unix)]
#[test]
fn read_from_path_ignore_perms_reads_bad_mode_file() {
    use erly_epmd::cookie::read_from_path_ignore_perms;
    let f = write_temp_with_mode(b"secretcookie", 0o644);
    // Normal read fails.
    assert!(
        matches!(
            read_from_path(f.path()),
            Err(CookieError::BadPermissions { .. })
        ),
        "0o644 must fail with read_from_path"
    );
    // Ignore-perms read succeeds.
    let cookie = read_from_path_ignore_perms(f.path())
        .expect("read_from_path_ignore_perms must succeed on 0o644");
    assert_eq!(cookie.as_atom().as_str(), "secretcookie");
}

/// A mode-0600 file succeeds through both paths, identically.
#[cfg(unix)]
#[test]
fn read_from_path_ignore_perms_accepts_correct_mode_too() {
    use erly_epmd::cookie::read_from_path_ignore_perms;
    let f = write_temp_with_mode(b"goodcookie", 0o600);
    let strict = read_from_path(f.path()).expect("read_from_path must succeed on 0o600");
    let lax = read_from_path_ignore_perms(f.path())
        .expect("read_from_path_ignore_perms must succeed on 0o600");
    // Each reader returns the file's actual content, not merely a value
    // the two paths happen to agree on.
    assert_eq!(strict.as_atom().as_str(), "goodcookie");
    assert_eq!(
        strict, lax,
        "both paths must accept a correct-mode file identically"
    );
}

/// Content validation still runs even when permission check is skipped.
#[cfg(unix)]
#[test]
fn read_from_path_ignore_perms_still_rejects_empty_body() {
    use erly_epmd::cookie::read_from_path_ignore_perms;
    let f = write_temp_with_mode(b"", 0o644);
    let err = read_from_path_ignore_perms(f.path()).expect_err("empty body must still fail");
    assert!(
        matches!(err, CookieError::EmptyCookie),
        "expected EmptyCookie, got {err:?}"
    );
}

/// Missing file still returns `NotFound` through the ignore-perms path.
#[test]
fn read_from_path_ignore_perms_missing_file_returns_not_found() {
    use erly_epmd::cookie::read_from_path_ignore_perms;
    let dir = tempfile::tempdir().expect("create temp dir");
    let path = dir.path().join("no_such_file");
    let err = read_from_path_ignore_perms(&path).expect_err("must fail on missing file");
    assert!(
        matches!(err, CookieError::NotFound),
        "expected NotFound, got {err:?}"
    );
}

// HOME-dependent paths are exercised by the `home_dependent_entry_points`
// unit test in `src/cookie/cookie.rs`, which injects explicit HOME and
// XDG_CONFIG_HOME roots into a helper instead of mutating the process
// environment, avoiding races when tests run in parallel.
