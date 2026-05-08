//! Unit tests for rizer-cookie.
//!
//! Permission tests are Unix-only; they are gated with `#[cfg(unix)]`.
//! All file I/O uses temp files created at runtime so that git mode
//! preservation is not a factor.

use std::io::Write as _;
use std::path::Path;

use rizer_cookie::{CookieError, create_at_path, ensure_default, read_from_path};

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

fn atom_value(cookie: &rizer_cookie::Cookie) -> &str {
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
    let path = Path::new("/tmp/rizer_cookie_this_file_does_not_exist_12345");
    let err = read_from_path(path).expect_err("should fail");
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
// read_default test
// ---------------------------------------------------------------------------

/// Single test exercising both `read_default` paths -- HOME pointing at a
/// directory with a valid cookie, and HOME unset returning NotFound.
///
/// Combined into one test because both mutate the process-global `HOME`
/// env var; running them as separate `#[test]`s would race when cargo
/// schedules them in parallel.
#[test]
fn read_default_home_paths() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let cookie_path = dir.path().join(".erlang.cookie");

    {
        let mut f = std::fs::File::create(&cookie_path).expect("create cookie file");
        f.write_all(b"testcookie").expect("write cookie");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cookie_path, std::fs::Permissions::from_mode(0o600))
            .expect("set mode");
    }

    // Save the existing HOME so we can restore it on exit (the test
    // shouldn't observably mutate global env beyond its own scope).
    let saved_home = std::env::var_os("HOME");

    // Phase 1: HOME points at our temp dir; expect read_default to find
    // and decode the cookie.
    // SAFETY: set_var is process-global and not thread-safe. We accept
    // the risk because both phases of this test mutate HOME in sequence
    // and no other test in this binary touches HOME.
    unsafe {
        std::env::set_var("HOME", dir.path());
    }
    let cookie = rizer_cookie::read_default().expect("read_default should succeed");
    assert_eq!(atom_value(&cookie), "testcookie");

    // Phase 2: HOME unset; expect NotFound.
    unsafe {
        std::env::remove_var("HOME");
    }
    let err = rizer_cookie::read_default().expect_err("should fail without HOME");
    assert!(
        matches!(err, CookieError::NotFound),
        "expected NotFound when HOME unset, got {err:?}"
    );

    // Restore the original HOME so subsequent tests / processes are
    // unaffected.
    unsafe {
        match saved_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
    }
}

// ---------------------------------------------------------------------------
// Coverage for error variants the happy-path tests don't exercise.
// ---------------------------------------------------------------------------

#[test]
fn read_directory_path_is_not_regular_file() {
    use rizer_cookie::FileKind;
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
fn read_symlink_path_is_not_regular_file() {
    use rizer_cookie::FileKind;
    // Make a symlink that points at a (valid) cookie file. The decoder
    // refuses symlinks even when the target itself is fine -- OTP rejects
    // anything `Type =/= regular` and we follow that contract via
    // symlink_metadata-first.
    let target = write_temp_with_mode(b"cookieval", 0o600);
    let link_dir = tempfile::tempdir().expect("create temp dir");
    let link_path = link_dir.path().join("link.cookie");
    std::os::unix::fs::symlink(target.path(), &link_path).expect("create symlink");
    let err = read_from_path(&link_path).expect_err("symlink should be rejected");
    assert!(
        matches!(
            err,
            CookieError::NotRegularFile {
                kind: FileKind::Symlink
            }
        ),
        "expected NotRegularFile{{Symlink}}, got {err:?}"
    );
}

#[test]
fn read_atom_construction_failure_on_overlong_body() {
    // Atom has a 255-character cap (rizer_symbols::Atom::from_utf8). A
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
// Cookie creation tests
// ---------------------------------------------------------------------------

#[test]
fn create_at_path_writes_valid_cookie() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let path = dir.path().join(".erlang.cookie");
    let cookie = create_at_path(&path).expect("create_at_path should succeed");
    let value = atom_value(&cookie);
    // OTP's alphabet: 20 uppercase ASCII letters.
    assert_eq!(value.len(), 20, "cookie should be 20 characters");
    assert!(
        value.chars().all(|c| c.is_ascii_uppercase()),
        "cookie should be uppercase ASCII only, got {value:?}"
    );
}

#[test]
fn create_at_path_file_is_readable_after_create() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let path = dir.path().join(".erlang.cookie");
    create_at_path(&path).expect("create_at_path should succeed");
    // The created file must round-trip through read_from_path.
    let cookie = read_from_path(&path).expect("read_from_path after create should succeed");
    let value = atom_value(&cookie);
    assert_eq!(value.len(), 20);
    assert!(value.chars().all(|c| c.is_ascii_uppercase()));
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
    assert_ne!(
        atom_value(&c1),
        atom_value(&c2),
        "two CSPRNG-generated cookies should differ"
    );
}

/// ensure_default creates the file when it is absent.
#[test]
fn ensure_default_creates_when_missing() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let cookie_path = dir.path().join(".erlang.cookie");

    // Sanity: file should not exist yet.
    assert!(!cookie_path.exists());

    let saved_home = std::env::var_os("HOME");
    // SAFETY: see read_default_home_paths for the same caveat.
    unsafe { std::env::set_var("HOME", dir.path()) };

    let cookie = ensure_default().expect("ensure_default should create and return a cookie");
    let value = atom_value(&cookie);

    unsafe {
        match saved_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
    }

    assert!(
        cookie_path.exists(),
        "cookie file should exist after ensure_default"
    );
    assert_eq!(value.len(), 20);
    assert!(value.chars().all(|c| c.is_ascii_uppercase()));
}

/// ensure_default returns the existing cookie when one is already present.
#[test]
fn ensure_default_reads_when_present() {
    let dir = tempfile::tempdir().expect("create temp dir");
    let cookie_path = dir.path().join(".erlang.cookie");

    {
        let mut f = std::fs::File::create(&cookie_path).expect("create cookie file");
        std::io::Write::write_all(&mut f, b"EXISTINGCOOKIE").expect("write");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cookie_path, std::fs::Permissions::from_mode(0o600))
            .expect("set mode");
    }

    let saved_home = std::env::var_os("HOME");
    unsafe { std::env::set_var("HOME", dir.path()) };

    let cookie = ensure_default().expect("ensure_default should return existing cookie");

    unsafe {
        match saved_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
    }

    assert_eq!(atom_value(&cookie), "EXISTINGCOOKIE");
}
