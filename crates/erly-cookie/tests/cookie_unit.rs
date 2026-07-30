//! Unit tests for erly-cookie.
//!
//! Permission tests are Unix-only; they are gated with `#[cfg(unix)]`.
//! All file I/O uses temp files created at runtime so that git mode
//! preservation is not a factor.

use std::io::Write as _;
use std::path::Path;

use erly_cookie::{
    CookieError, create_at_path, read_default, read_default_ignore_perms, read_from_path,
};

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

fn atom_value(cookie: &erly_cookie::Cookie) -> &str {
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
    let path = Path::new("/tmp/erly_cookie_this_file_does_not_exist_12345");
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

/// All `HOME`- and `XDG_CONFIG_HOME`-mutating tests are funnelled into
/// this single sequential function to avoid process-global env-var races
/// when cargo schedules tests in parallel.
///
/// Phases:
///  1. HOME set, file at HOME -> reads HOME path.
///  2. HOME set, missing at HOME, file at $XDG_CONFIG_HOME/erlang -> reads XDG.
///  3. HOME set, missing at both, ensure_default -> creates at HOME.
///  4. HOME set, existing file, ensure_default -> returns existing.
///  5. HOME unset, XDG_CONFIG_HOME set, file at XDG -> reads XDG.
///  6. HOME unset, XDG_CONFIG_HOME set, missing -> ensure_default creates at XDG.
///  7. HOME unset, XDG_CONFIG_HOME unset -> NoHomeAndNoXdg from both read_default
///     and ensure_default.
///  8. (Unix) HOME set, bad-perms cookie at HOME -> read_default rejects,
///     read_default_ignore_perms reads it anyway.
#[test]
fn home_dependent_entry_points() {
    use erly_cookie::ensure_default;

    let saved_home = std::env::var_os("HOME");
    let saved_xdg = std::env::var_os("XDG_CONFIG_HOME");

    // Helper: write a cookie file with owner-read-write permissions.
    let write_cookie = |path: &std::path::Path, content: &[u8]| {
        let mut f = std::fs::File::create(path).expect("create cookie file");
        f.write_all(content).expect("write cookie");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .expect("set mode");
        }
    };

    // SAFETY: set_var / remove_var are process-global and not thread-safe.
    // Every HOME- and XDG_CONFIG_HOME-touching test is funnelled here to
    // avoid parallel-test races.

    // Phase 1: HOME set, file at HOME -> reads HOME path.
    {
        let dir = tempfile::tempdir().expect("create temp dir");
        let cookie_path = dir.path().join(".erlang.cookie");
        write_cookie(&cookie_path, b"testcookie");
        unsafe {
            std::env::set_var("HOME", dir.path());
            std::env::remove_var("XDG_CONFIG_HOME");
        }
        let cookie = read_default().expect("phase 1: read_default should succeed");
        assert_eq!(atom_value(&cookie), "testcookie", "phase 1");
        let cookie = read_default_ignore_perms()
            .expect("phase 1: read_default_ignore_perms should succeed on valid perms");
        assert_eq!(atom_value(&cookie), "testcookie", "phase 1 ignore_perms");
    }

    // Phase 2: HOME set, missing at HOME, file at $XDG_CONFIG_HOME/erlang ->
    // reads XDG path.  This is the core new behavior: before the fix, the
    // XDG fallback did not exist, so this path was not reachable.
    {
        let home_dir = tempfile::tempdir().expect("create home temp dir");
        let xdg_dir = tempfile::tempdir().expect("create xdg temp dir");
        let xdg_erlang_dir = xdg_dir.path().join("erlang");
        std::fs::create_dir_all(&xdg_erlang_dir).expect("create erlang subdir");
        let xdg_cookie = xdg_erlang_dir.join(".erlang.cookie");
        write_cookie(&xdg_cookie, b"xdgcookie");
        // HOME points to home_dir (no .erlang.cookie there).
        unsafe {
            std::env::set_var("HOME", home_dir.path());
            std::env::set_var("XDG_CONFIG_HOME", xdg_dir.path());
        }
        let cookie = read_default()
            .expect("phase 2: read_default should fall through to XDG when HOME cookie absent");
        assert_eq!(
            atom_value(&cookie),
            "xdgcookie",
            "phase 2: should read XDG cookie"
        );
        let cookie = read_default_ignore_perms()
            .expect("phase 2: read_default_ignore_perms should fall through to XDG");
        assert_eq!(atom_value(&cookie), "xdgcookie", "phase 2 ignore_perms");
    }

    // Phase 3: HOME set, missing at both, ensure_default -> creates at HOME.
    {
        let home_dir = tempfile::tempdir().expect("create home temp dir");
        let xdg_dir = tempfile::tempdir().expect("create xdg temp dir");
        // XDG erlang dir exists but has no cookie file.
        let xdg_erlang_dir = xdg_dir.path().join("erlang");
        std::fs::create_dir_all(&xdg_erlang_dir).expect("create erlang subdir");
        let home_cookie = home_dir.path().join(".erlang.cookie");
        unsafe {
            std::env::set_var("HOME", home_dir.path());
            std::env::set_var("XDG_CONFIG_HOME", xdg_dir.path());
        }
        assert!(!home_cookie.exists(), "phase 3 sanity: HOME cookie absent");
        let cookie = ensure_default().expect("phase 3: ensure_default should create at HOME");
        assert!(home_cookie.exists(), "phase 3: cookie created at HOME path");
        let value = atom_value(&cookie);
        assert_eq!(value.len(), 20, "phase 3: 20 chars");
        assert!(
            value.chars().all(|c| c.is_ascii_uppercase()),
            "phase 3: uppercase"
        );
    }

    // Phase 4: HOME set, existing cookie, ensure_default -> returns existing.
    {
        let dir = tempfile::tempdir().expect("create temp dir");
        let cookie_path = dir.path().join(".erlang.cookie");
        write_cookie(&cookie_path, b"EXISTINGCOOKIE");
        unsafe {
            std::env::set_var("HOME", dir.path());
            std::env::remove_var("XDG_CONFIG_HOME");
        }
        let cookie = ensure_default().expect("phase 4: ensure_default should return existing");
        assert_eq!(atom_value(&cookie), "EXISTINGCOOKIE", "phase 4");
    }

    // Phase 5: HOME unset, XDG_CONFIG_HOME set, file at XDG -> reads XDG.
    {
        let xdg_dir = tempfile::tempdir().expect("create xdg temp dir");
        let xdg_erlang_dir = xdg_dir.path().join("erlang");
        std::fs::create_dir_all(&xdg_erlang_dir).expect("create erlang subdir");
        let xdg_cookie = xdg_erlang_dir.join(".erlang.cookie");
        write_cookie(&xdg_cookie, b"xdgonly");
        unsafe {
            std::env::remove_var("HOME");
            std::env::set_var("XDG_CONFIG_HOME", xdg_dir.path());
        }
        let cookie = read_default()
            .expect("phase 5: read_default with HOME unset + XDG file should succeed");
        assert_eq!(atom_value(&cookie), "xdgonly", "phase 5");
    }

    // Phase 6: HOME unset, XDG_CONFIG_HOME set, missing directory and
    // cookie -> ensure_default creates both at the XDG path.
    {
        let xdg_dir = tempfile::tempdir().expect("create xdg temp dir");
        let xdg_erlang_dir = xdg_dir.path().join("erlang");
        let xdg_cookie = xdg_erlang_dir.join(".erlang.cookie");
        unsafe {
            std::env::remove_var("HOME");
            std::env::set_var("XDG_CONFIG_HOME", xdg_dir.path());
        }
        assert!(
            !xdg_erlang_dir.exists(),
            "phase 6 sanity: XDG erlang directory absent"
        );
        assert!(!xdg_cookie.exists(), "phase 6 sanity: XDG cookie absent");
        let cookie =
            ensure_default().expect("phase 6: ensure_default with HOME unset should create at XDG");
        assert!(
            xdg_erlang_dir.is_dir(),
            "phase 6: XDG erlang directory created"
        );
        assert!(xdg_cookie.exists(), "phase 6: cookie created at XDG path");
        let value = atom_value(&cookie);
        assert_eq!(value.len(), 20, "phase 6: 20 chars");
        assert!(
            value.chars().all(|c| c.is_ascii_uppercase()),
            "phase 6: uppercase"
        );
    }

    // Phase 7: HOME unset, XDG_CONFIG_HOME unset -> NoHomeAndNoXdg.
    {
        unsafe {
            std::env::remove_var("HOME");
            std::env::remove_var("XDG_CONFIG_HOME");
        }
        let err =
            read_default().expect_err("phase 7: read_default should fail with no HOME or XDG");
        assert!(
            matches!(err, CookieError::NoHomeAndNoXdg),
            "phase 7: expected NoHomeAndNoXdg from read_default, got {err:?}"
        );
        let err =
            ensure_default().expect_err("phase 7: ensure_default should fail with no HOME or XDG");
        assert!(
            matches!(err, CookieError::NoHomeAndNoXdg),
            "phase 7: expected NoHomeAndNoXdg from ensure_default, got {err:?}"
        );
        let err = read_default_ignore_perms()
            .expect_err("phase 7: read_default_ignore_perms should fail with no HOME or XDG");
        assert!(
            matches!(err, CookieError::NoHomeAndNoXdg),
            "phase 7: expected NoHomeAndNoXdg from read_default_ignore_perms, got {err:?}"
        );
    }

    // Phase 8 (Unix): HOME set, bad-perms (0o644) cookie at HOME.
    // read_default rejects with BadPermissions; read_default_ignore_perms
    // skips the perm check and reads the value, proving the routing layer
    // reaches the HOME path and honours the ignore-perms flag.
    #[cfg(unix)]
    {
        let dir = tempfile::tempdir().expect("create temp dir");
        let cookie_path = dir.path().join(".erlang.cookie");
        write_cookie(&cookie_path, b"laxperms");
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&cookie_path, std::fs::Permissions::from_mode(0o644))
                .expect("set bad mode");
        }
        unsafe {
            std::env::set_var("HOME", dir.path());
            std::env::remove_var("XDG_CONFIG_HOME");
        }
        let err = read_default().expect_err("phase 8: read_default should reject 0o644");
        assert!(
            matches!(err, CookieError::BadPermissions { .. }),
            "phase 8: expected BadPermissions from read_default, got {err:?}"
        );
        let cookie = read_default_ignore_perms()
            .expect("phase 8: read_default_ignore_perms must skip bad perms");
        assert_eq!(atom_value(&cookie), "laxperms", "phase 8");
    }

    // Restore the original env vars so subsequent tests / processes are unaffected.
    unsafe {
        match saved_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
        match saved_xdg {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
    }
}

// ---------------------------------------------------------------------------
// Coverage for error variants the happy-path tests don't exercise.
// ---------------------------------------------------------------------------

#[test]
fn read_directory_path_is_not_regular_file() {
    use erly_cookie::FileKind;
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
    use erly_cookie::FileKind;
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
    assert_ne!(
        atom_value(&c1),
        atom_value(&c2),
        "two CSPRNG-generated cookies should differ"
    );
}

// ---------------------------------------------------------------------------
// read_from_path_ignore_perms tests (Unix only for permission variants)
// ---------------------------------------------------------------------------

/// A mode-0644 file that fails `read_from_path` succeeds with
/// `read_from_path_ignore_perms`.
#[cfg(unix)]
#[test]
fn read_from_path_ignore_perms_reads_bad_mode_file() {
    use erly_cookie::read_from_path_ignore_perms;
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

/// A mode-0600 file succeeds identically through both paths.
#[cfg(unix)]
#[test]
fn read_from_path_ignore_perms_accepts_correct_mode_too() {
    use erly_cookie::read_from_path_ignore_perms;
    let f = write_temp_with_mode(b"goodcookie", 0o600);
    let cookie = read_from_path_ignore_perms(f.path())
        .expect("read_from_path_ignore_perms must succeed on 0o600");
    assert_eq!(cookie.as_atom().as_str(), "goodcookie");
}

/// Content validation still runs even when permission check is skipped.
#[cfg(unix)]
#[test]
fn read_from_path_ignore_perms_still_rejects_empty_body() {
    use erly_cookie::read_from_path_ignore_perms;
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
    use erly_cookie::read_from_path_ignore_perms;
    let path = std::path::Path::new("/tmp/erly_cookie_ignore_perms_no_such_file_99999");
    let err = read_from_path_ignore_perms(path).expect_err("must fail on missing file");
    assert!(
        matches!(err, CookieError::NotFound),
        "expected NotFound, got {err:?}"
    );
}

// HOME-dependent paths are exercised in the single combined test
// `home_dependent_entry_points` above to avoid HOME-mutation races
// when cargo schedules tests in parallel.
