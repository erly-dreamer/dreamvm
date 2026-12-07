//! `Cookie` newtype and the public read / create entry points.

use std::ffi::OsStr;
use std::path::Path;

use erly_symbols::Atom;
use rand::Rng as _;

use crate::cookie::error::{CookieError, FileKind};

/// An Erlang authentication cookie.
///
/// Newtype wrapping an [`Atom`] so callers cannot accidentally
/// compare a cookie against an unrelated atom. The underlying
/// `Atom` is recoverable via [`Cookie::as_atom`] / [`Cookie::into_atom`]
/// for the distribution handshake, which never transmits the cookie
/// itself: each side proves knowledge of it through a challenge-
/// response digest.
///
/// Cookies are only constructed by reading them through a `read_*`
/// function: there is no public `from_str`-shaped constructor, so the
/// OTP content checks cannot be bypassed. The strict readers also
/// enforce OTP's owner-only permission rule; the `_ignore_perms`
/// variants skip exactly that rule (for warn-and-continue policies)
/// and still enforce every content check. Callers with a cookie from
/// a flag or environment variable should pass it directly to the
/// distribution layer as an [`Atom`].
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Cookie(Atom);

impl Cookie {
    /// Borrow the underlying `Atom`.
    pub fn as_atom(&self) -> &Atom {
        &self.0
    }

    /// Consume the cookie and return the underlying `Atom`.
    pub fn into_atom(self) -> Atom {
        self.0
    }
}

impl std::fmt::Debug for Cookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The cookie is an authentication secret; the wrapped atom's
        // own Debug prints its full string, so neither impl forwards.
        f.write_str("Cookie(<redacted>)")
    }
}

impl std::fmt::Display for Cookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Cookies are an authentication secret; never print the body.
        f.write_str("Cookie(<redacted>)")
    }
}

/// Read the Erlang cookie using OTP's two-tier path search
/// (`auth.erl:432-477`).
///
/// Resolution order (Linux only; macOS and Windows callers should
/// compute the platform path and use [`read_from_path`]):
///
/// 1. If `$HOME` is set: try `$HOME/.erlang.cookie`. On `enoent`
///    only, fall through to (2). On any other filesystem error,
///    surface it as [`CookieError::Io`] and stop.
/// 2. Try `$XDG_CONFIG_HOME/erlang/.erlang.cookie`, falling back
///    to `$HOME/.config/erlang/.erlang.cookie` when `$XDG_CONFIG_HOME`
///    is unset (but `$HOME` is set).
/// 3. If `$HOME` is unset and `$XDG_CONFIG_HOME` is also unset, no
///    path can be derived; returns [`CookieError::NoHomeAndNoXdg`].
///
/// Empty `$HOME` or `$XDG_CONFIG_HOME` values count as unset: no
/// candidate ever falls back to the process working directory.
///
/// Validates owner-only permissions (Unix) and OTP-equivalent
/// content rules. See [`CookieError`] for the typed reject paths.
pub fn read_default() -> Result<Cookie, CookieError> {
    let home = std::env::var_os("HOME");
    let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME");
    read_default_with(home.as_deref(), xdg_config_home.as_deref())
}

/// [`read_default`] with `home` and `xdg_config_home` in place of `$HOME` and
/// `$XDG_CONFIG_HOME`, for a node started with another `-home`.
pub fn read_default_with(
    home: Option<&OsStr>,
    xdg_config_home: Option<&OsStr>,
) -> Result<Cookie, CookieError> {
    read_default_via(home, xdg_config_home, read_from_path)
}

/// Read the Erlang cookie using the same two-tier path search as
/// [`read_default`], but skipping Unix permission enforcement.
///
/// Use this when you have already detected a bad-permission condition
/// (e.g. [`CookieError::BadPermissions`] from [`read_default`]) and
/// want to retrieve the cookie value for a warn-and-continue policy.
/// All other validations (regular-file, non-empty, printable ASCII body)
/// still apply.
///
/// On Windows this is identical to [`read_default`] (no Unix mode bits).
pub fn read_default_ignore_perms() -> Result<Cookie, CookieError> {
    let home = std::env::var_os("HOME");
    let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME");
    read_default_ignore_perms_with(home.as_deref(), xdg_config_home.as_deref())
}

/// [`read_default_ignore_perms`] with `home` and `xdg_config_home` in place of
/// `$HOME` and `$XDG_CONFIG_HOME`.
pub fn read_default_ignore_perms_with(
    home: Option<&OsStr>,
    xdg_config_home: Option<&OsStr>,
) -> Result<Cookie, CookieError> {
    read_default_via(home, xdg_config_home, read_from_path_ignore_perms)
}

/// The OTP two-tier default candidates in search order:
/// `$HOME/.erlang.cookie`, then the XDG config path
/// (`$XDG_CONFIG_HOME/erlang/`, falling back to `$HOME/.config/erlang/`).
///
/// Empty `HOME` or `XDG_CONFIG_HOME` values count as unset: an empty
/// root joined with a relative component would silently move the
/// candidate into the process working directory. Either component is
/// `None` when no usable root exists for it.
fn default_cookie_candidates(
    home: Option<&OsStr>,
    xdg_config_home: Option<&OsStr>,
) -> (Option<std::path::PathBuf>, Option<std::path::PathBuf>) {
    let home_root = home.filter(|h| !h.is_empty()).map(std::path::PathBuf::from);
    let xdg_root = match (xdg_config_home, home_root.as_ref()) {
        (Some(xdg), _) if !xdg.is_empty() => Some(std::path::PathBuf::from(xdg)),
        (_, Some(home)) => Some(home.join(".config")),
        _ => None,
    };
    (
        home_root.map(|root| root.join(".erlang.cookie")),
        xdg_root.map(|root| root.join("erlang").join(".erlang.cookie")),
    )
}

/// Walk the default candidates in order with `read`, continuing only on
/// absence (per OTP `auth.erl:435-469`).
///
/// A derived-but-missing cookie file is [`CookieError::NotFound`];
/// [`CookieError::NoHomeAndNoXdg`] is reserved for the case where no
/// candidate path could be derived at all.
fn read_default_via(
    home: Option<&OsStr>,
    xdg_config_home: Option<&OsStr>,
    read: fn(&Path) -> Result<Cookie, CookieError>,
) -> Result<Cookie, CookieError> {
    let (home_path, xdg_path) = default_cookie_candidates(home, xdg_config_home);
    let mut derived = false;
    for path in [home_path, xdg_path].into_iter().flatten() {
        derived = true;
        match read(&path) {
            Ok(cookie) => return Ok(cookie),
            Err(CookieError::NotFound) => {}
            Err(e) => return Err(e),
        }
    }
    if derived {
        Err(CookieError::NotFound)
    } else {
        Err(CookieError::NoHomeAndNoXdg)
    }
}

/// Read the cookie from an explicit filesystem path, skipping Unix
/// permission checks.
///
/// Identical to [`read_from_path`] except the `mode & 0o077` guard is
/// not enforced. Useful for callers that have already detected a
/// bad-permission condition and want to retrieve the cookie value for
/// a warn-and-continue policy. All other validations (regular-file,
/// non-empty, printable ASCII body) still apply.
///
/// On Windows permission bits have no meaning; this function and
/// [`read_from_path`] behave identically.
pub fn read_from_path_ignore_perms(path: &Path) -> Result<Cookie, CookieError> {
    read_cookie_file(path, true)
}

/// Read the cookie from an explicit filesystem path.
///
/// Same validation as [`read_default`], but from the supplied path.
/// Use this for release deployments, container setups, or override
/// flags that materialise the cookie to a known file.
pub fn read_from_path(path: &Path) -> Result<Cookie, CookieError> {
    read_cookie_file(path, false)
}

/// Validate and read the cookie at `path` through the opened handle.
///
/// OTP checks attributes on a path stat and then opens the path again
/// (`auth.erl:479-516`), so the two observations can disagree about
/// which object supplies the bytes. DREAM first rejects non-regular
/// targets by stat -- following symlinks, exactly as OTP's
/// `raw_read_file_info` does -- so discovery never *opens* one:
/// `File::open` on a FIFO blocks until a writer appears and would hang
/// startup. The open handle's fstat then remains the authority for the
/// mode, and the body is read through that same handle, so the
/// predicates bind to the object supplying the bytes.
///
/// `skip_owner_only` selects the explicit warn-and-continue policy:
/// the owner-only Unix mode guard is skipped, every other check still
/// applies.
fn read_cookie_file(path: &Path, skip_owner_only: bool) -> Result<Cookie, CookieError> {
    // 1. Stat the path and reject non-regular targets before opening,
    //    the check OTP's `check_attributes` performs (`Type =/=
    //    regular`). A missing path is classified here too.
    let metadata = std::fs::metadata(path).map_err(classify_open_error)?;
    if !metadata.is_file() {
        return Err(CookieError::NotRegularFile {
            kind: classify_file_type(metadata.file_type()),
        });
    }

    // 2. Open the file and fstat it: this handle's metadata is the
    //    authority for everything read below.
    let mut file = std::fs::File::open(path).map_err(classify_open_error)?;
    let metadata = file.metadata().map_err(|e| CookieError::Io { source: e })?;

    //    The type check repeats on the open handle: the fstat is the
    //    authority for what the bytes below are read from, so a target
    //    swapped between the stat and the open is still caught here.
    if !metadata.is_file() {
        return Err(CookieError::NotRegularFile {
            kind: classify_file_type(metadata.file_type()),
        });
    }

    // 3. Unix: validate owner-only permissions on the open file.
    if !skip_owner_only {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = metadata.permissions().mode();
            if mode & 0o077 != 0 {
                return Err(CookieError::BadPermissions { mode });
            }
        }
    }

    // 4. Read the body through the validated handle. `read_to_end`
    //    grows the buffer with `try_reserve` and reports a typed error,
    //    so a huge or sparse file cannot abort the process.
    use std::io::Read as _;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|e| CookieError::Io { source: e })?;

    // 5. Validate body per OTP check_cookie/check_cookie1 rules.
    let body = validate_cookie_bytes(&bytes)?;

    // 6. Construct Atom from body bytes.
    let atom = Atom::from_utf8(&body).map_err(|source| CookieError::AtomConstruction { source })?;

    Ok(Cookie(atom))
}

/// Project an open failure onto the typed cookie errors: absence is
/// [`CookieError::NotFound`], everything else is I/O.
fn classify_open_error(e: std::io::Error) -> CookieError {
    if e.kind() == std::io::ErrorKind::NotFound {
        CookieError::NotFound
    } else {
        CookieError::Io { source: e }
    }
}

/// Read the Erlang cookie if it exists; create it if it does not.
///
/// Matches OTP's `auth:read_cookie/0` read-or-create semantics
/// (`auth.erl:432-477`). The two-tier path search is the same as
/// [`read_default`]:
///
/// 1. If `$HOME` is set and `$HOME/.erlang.cookie` exists, return it.
/// 2. If `$HOME` is set and `$HOME/.erlang.cookie` is absent (`enoent`),
///    fall through to the XDG path.
/// 3. If the XDG path exists, return it.
/// 4. If neither path exists, create the cookie file:
///    - at `$HOME/.erlang.cookie` when `$HOME` is set (OTP `auth.erl:447`);
///    - at the XDG path when `$HOME` is unset but `$XDG_CONFIG_HOME` is set
///      (OTP `auth.erl:466`).
/// 5. If no candidate path can be derived, returns
///    [`CookieError::NoHomeAndNoXdg`].
///
/// The generated cookie is 20 uppercase ASCII letters (`A-Z`), produced by
/// the thread-local CSPRNG. File mode is `0o400` on Unix, established at
/// creation.
///
/// Publication is by exclusive creation: the lookups and the create are
/// separate filesystem operations, and a file that appears in between wins
/// the race and is adopted (read and validated through the strict reader)
/// instead of being replaced.
pub fn ensure_default() -> Result<Cookie, CookieError> {
    let home = std::env::var_os("HOME");
    let xdg_config_home = std::env::var_os("XDG_CONFIG_HOME");
    ensure_default_with(home.as_deref(), xdg_config_home.as_deref())
}

/// [`ensure_default`] with `home` and `xdg_config_home` in place of `$HOME` and
/// `$XDG_CONFIG_HOME`.
pub fn ensure_default_with(
    home: Option<&OsStr>,
    xdg_config_home: Option<&OsStr>,
) -> Result<Cookie, CookieError> {
    // Share the ordered two-tier search with the readers; create only
    // when the search comes up absent everywhere.
    match read_default_via(home, xdg_config_home, read_from_path) {
        Ok(cookie) => return Ok(cookie),
        Err(CookieError::NotFound) => {}
        Err(e) => return Err(e),
    }

    // Both absent (or inapplicable): create at the preferred location.
    // Preference: HOME path if $HOME is set (OTP auth.erl:447), else XDG
    // path if resolvable (OTP auth.erl:466), else no-path error.
    let (home_path, xdg_path) = default_cookie_candidates(home, xdg_config_home);
    let create_path = home_path.or(xdg_path).ok_or(CookieError::NoHomeAndNoXdg)?;

    // Publish by exclusive creation, so a concurrent creator wins the
    // race and is adopted rather than replaced.
    let cookie_str = gen_cookie_string();
    match write_cookie_file(&create_path, cookie_str.as_bytes(), false) {
        Ok(()) => {}
        Err(CookieError::Io { source }) if source.kind() == std::io::ErrorKind::AlreadyExists => {
            return read_from_path(&create_path);
        }
        Err(e) => return Err(e),
    }

    // The freshly minted bytes are known: construct the cookie from them
    // rather than re-reading the file just written.
    let atom = Atom::from_utf8(cookie_str.as_bytes())
        .map_err(|source| CookieError::AtomConstruction { source })?;
    Ok(Cookie(atom))
}

/// Write a fresh cookie to `path`, set mode `0o400`, and return the cookie.
///
/// The generated cookie is 20 uppercase letters (`A-Z`) produced by the
/// thread-local CSPRNG. This is OTP's `create_cookie/1` output alphabet
/// but with a cryptographically strong RNG instead of OTP's LCG.
///
/// Unlike OTP's direct `file:open/2` call, creates missing parent
/// directories before writing the cookie so clean XDG paths work.
/// Existing files are replaced. Errors on any filesystem failure.
/// Callers that want read-or-create semantics should use
/// [`ensure_default`].
pub fn create_at_path(path: &Path) -> Result<Cookie, CookieError> {
    let cookie_str = gen_cookie_string();
    write_cookie_file(path, cookie_str.as_bytes(), true)?;
    // The freshly minted bytes are known: construct the cookie from them
    // rather than re-reading the file just written.
    let atom = Atom::from_utf8(cookie_str.as_bytes())
        .map_err(|source| CookieError::AtomConstruction { source })?;
    Ok(Cookie(atom))
}

/// Generate a 20-character cookie string from `A-Z` using the thread-local
/// CSPRNG. Matches OTP's `random_cookie/3` output alphabet.
fn gen_cookie_string() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut rng = rand::rng();
    (0..20)
        .map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char)
        .collect()
}

/// Write `content` to `path` at Unix mode `0o400`, keeping the
/// permission decision bound to the one open file.
///
/// With `replace` an existing file is truncated and rewritten; without
/// it the create is exclusive and an existing path is left untouched --
/// its `ErrorKind::AlreadyExists` failure is how [`ensure_default`]
/// adopts the winner of a create race instead of replacing it.
///
/// The file is created owner-only (`OpenOptions::mode` applies at
/// creation), and the mode is then always tightened through the open
/// handle before any byte is written: `mode()` is subject to the
/// process umask, and an incumbent being replaced keeps its old mode at
/// `open`. No credential byte is ever stored under broader access than
/// owner-only, matching OTP's explicit `raw_write_file_info` mode set
/// (`auth.erl:542-560`).
fn write_cookie_file(path: &Path, content: &[u8], replace: bool) -> Result<(), CookieError> {
    use std::io::Write as _;
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|e| CookieError::Io { source: e })?;
    }
    let mut options = std::fs::OpenOptions::new();
    options
        .write(true)
        .create(replace)
        .create_new(!replace)
        .truncate(replace);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o400);
    }
    let mut file = options
        .open(path)
        .map_err(|e| CookieError::Io { source: e })?;
    #[cfg(unix)]
    {
        // `mode()` is subject to the umask, so always tighten the mode
        // through the open handle before any byte is written.
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o400))
            .map_err(|e| CookieError::Io { source: e })?;
    }
    file.write_all(content)
        .map_err(|e| CookieError::Io { source: e })?;
    Ok(())
}

/// Classify a non-regular file type for error reporting.
///
/// Called with metadata from either cookie-file observation: the
/// pre-open stat of the path or the open handle's fstat. Both resolve
/// symlinks, so the `FileType` is the resolved target and
/// `ft.is_symlink()` is always false here.
fn classify_file_type(ft: std::fs::FileType) -> FileKind {
    if ft.is_dir() {
        return FileKind::Directory;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        if ft.is_fifo() {
            return FileKind::Fifo;
        }
        FileKind::Other(format!("{ft:?}"))
    }
    #[cfg(not(unix))]
    {
        let _ = ft;
        FileKind::Other("unknown".to_string())
    }
}

/// Walk bytes per OTP's `check_cookie/2` + `check_cookie1/2` rules.
///
/// Returns the body bytes (printable-ASCII portion), or an error.
/// The body excludes any trailing `\n`, `\r`, or space bytes that
/// appear after the first non-body character.
///
/// Validation runs over the borrowed bytes in one pass and only the
/// (small) body is copied out, so the retained allocation is bounded
/// by the cookie body rather than the raw file length.
fn validate_cookie_bytes(bytes: &[u8]) -> Result<Vec<u8>, CookieError> {
    let mut body_end = 0;
    let mut in_trailing = false;

    for (pos, &byte) in bytes.iter().enumerate() {
        if in_trailing {
            // check_cookie1: only \n, \r, space allowed.
            match byte {
                b'\n' | b'\r' | b' ' => {}
                _ => {
                    return Err(CookieError::BadCharacter {
                        byte,
                        position: pos,
                    });
                }
            }
        } else {
            // check_cookie: body is 0x20..=0x7E (OTP's $\s..$~).
            match byte {
                0x20..=0x7E => body_end = pos + 1,
                _ => {
                    // First non-body byte: switch to trailing mode.
                    // Space (0x20) is in the body range so never reaches
                    // here; \n and \r are the common triggers.
                    in_trailing = true;
                    match byte {
                        b'\n' | b'\r' => {}
                        _ => {
                            return Err(CookieError::BadCharacter {
                                byte,
                                position: pos,
                            });
                        }
                    }
                }
            }
        }
    }

    if body_end == 0 {
        return Err(CookieError::EmptyCookie);
    }

    Ok(bytes[..body_end].to_vec())
}

#[cfg(test)]
mod env_tests {
    use super::*;
    use std::io::Write as _;

    fn write_cookie(path: &Path, content: &[u8]) {
        let mut f = std::fs::File::create(path).expect("create cookie file");
        f.write_all(content).expect("write cookie");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .expect("set mode");
        }
    }

    #[test]
    fn empty_env_values_are_treated_as_unset() {
        // An empty HOME must not derive a working-directory-relative
        // candidate ("" joined with ".erlang.cookie" is relative), and
        // an empty XDG_CONFIG_HOME must not either. With no usable
        // root the typed result is NoHomeAndNoXdg, never a relative
        // lookup.
        use std::ffi::OsStr;
        let empty = OsStr::new("");
        for (home, xdg) in [
            (Some(empty), None),
            (Some(empty), Some(empty)),
            (None, Some(empty)),
        ] {
            let err = read_default_with(home, xdg)
                .expect_err("empty roots must fail with NoHomeAndNoXdg");
            assert!(
                matches!(err, CookieError::NoHomeAndNoXdg),
                "read_default_with({home:?}, {xdg:?}): expected NoHomeAndNoXdg, got {err:?}"
            );
            // The diagnostic must say the roots must be *usable*
            // (non-empty), not merely that they are unset.
            assert_eq!(
                err.to_string(),
                "cannot locate cookie file: neither $HOME nor $XDG_CONFIG_HOME \
                 is set to a usable value"
            );
            let err = read_default_ignore_perms_with(home, xdg)
                .expect_err("empty roots must fail with NoHomeAndNoXdg");
            assert!(
                matches!(err, CookieError::NoHomeAndNoXdg),
                "read_default_ignore_perms_with({home:?}, {xdg:?}): expected NoHomeAndNoXdg, got {err:?}"
            );
            let err = ensure_default_with(home, xdg)
                .expect_err("empty roots must fail with NoHomeAndNoXdg");
            assert!(
                matches!(err, CookieError::NoHomeAndNoXdg),
                "ensure_default_with({home:?}, {xdg:?}): expected NoHomeAndNoXdg, got {err:?}"
            );
        }
    }

    #[test]
    fn exclusive_create_never_replaces_an_incumbent() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().expect("create temp dir");
        let path = dir.path().join(".erlang.cookie");
        {
            let mut incumbent = std::fs::File::create(&path).expect("create incumbent");
            incumbent.write_all(b"INCUMBENT").expect("write incumbent");
        }
        let err = write_cookie_file(&path, b"FRESH", false)
            .expect_err("exclusive create must refuse an existing file");
        let source = match err {
            CookieError::Io { source } => source,
            other => panic!("expected Io, got {other:?}"),
        };
        assert_eq!(
            source.kind(),
            std::io::ErrorKind::AlreadyExists,
            "must surface AlreadyExists, got {source}"
        );
        let bytes = std::fs::read(&path).expect("read incumbent back");
        assert_eq!(bytes, b"INCUMBENT", "incumbent must be untouched");
    }

    #[test]
    fn home_dependent_entry_points() {
        // Phase 1: HOME set, file at HOME -> reads HOME path.
        {
            let dir = tempfile::tempdir().expect("create temp dir");
            let cookie_path = dir.path().join(".erlang.cookie");
            write_cookie(&cookie_path, b"testcookie");
            let cookie = read_default_with(Some(dir.path().as_os_str()), None)
                .expect("phase 1: read_default should succeed");
            assert_eq!(cookie.as_atom().as_str(), "testcookie", "phase 1");
            let cookie = read_default_ignore_perms_with(Some(dir.path().as_os_str()), None)
                .expect("phase 1: read_default_ignore_perms should succeed on valid perms");
            assert_eq!(
                cookie.as_atom().as_str(),
                "testcookie",
                "phase 1 ignore_perms"
            );
        }

        // Phase 2: HOME set, missing at HOME, file at $XDG_CONFIG_HOME/erlang -> reads XDG path.
        {
            let home_dir = tempfile::tempdir().expect("create home temp dir");
            let xdg_dir = tempfile::tempdir().expect("create xdg temp dir");
            let xdg_erlang_dir = xdg_dir.path().join("erlang");
            std::fs::create_dir_all(&xdg_erlang_dir).expect("create erlang subdir");
            write_cookie(&xdg_erlang_dir.join(".erlang.cookie"), b"xdgcookie");
            let cookie = read_default_with(
                Some(home_dir.path().as_os_str()),
                Some(xdg_dir.path().as_os_str()),
            )
            .expect("phase 2: read_default should fall through to XDG when HOME cookie absent");
            assert_eq!(cookie.as_atom().as_str(), "xdgcookie", "phase 2");
            let cookie = read_default_ignore_perms_with(
                Some(home_dir.path().as_os_str()),
                Some(xdg_dir.path().as_os_str()),
            )
            .expect("phase 2: read_default_ignore_perms should fall through to XDG");
            assert_eq!(
                cookie.as_atom().as_str(),
                "xdgcookie",
                "phase 2 ignore_perms"
            );
        }

        // Phase 3: HOME set, missing at both, ensure_default -> creates at HOME.
        {
            let home_dir = tempfile::tempdir().expect("create home temp dir");
            let xdg_dir = tempfile::tempdir().expect("create xdg temp dir");
            let xdg_erlang_dir = xdg_dir.path().join("erlang");
            std::fs::create_dir_all(&xdg_erlang_dir).expect("create erlang subdir");
            let home_cookie = home_dir.path().join(".erlang.cookie");
            assert!(!home_cookie.exists(), "phase 3 sanity: HOME cookie absent");
            let cookie = ensure_default_with(
                Some(home_dir.path().as_os_str()),
                Some(xdg_dir.path().as_os_str()),
            )
            .expect("phase 3: ensure_default should create at HOME");
            assert!(home_cookie.exists(), "phase 3: cookie created at HOME path");
            let value = cookie.as_atom().as_str();
            assert_eq!(value.len(), 20, "phase 3: 20 chars");
            assert!(
                value.chars().all(|c| c.is_ascii_uppercase()),
                "phase 3: uppercase"
            );
        }

        // Phase 4: HOME set, existing cookie, ensure_default -> returns existing.
        {
            let dir = tempfile::tempdir().expect("create temp dir");
            write_cookie(&dir.path().join(".erlang.cookie"), b"EXISTINGCOOKIE");
            let cookie = ensure_default_with(Some(dir.path().as_os_str()), None)
                .expect("phase 4: ensure_default should return existing");
            assert_eq!(cookie.as_atom().as_str(), "EXISTINGCOOKIE", "phase 4");
        }

        // Phase 5: HOME unset, XDG_CONFIG_HOME set, file at XDG -> reads XDG.
        {
            let xdg_dir = tempfile::tempdir().expect("create xdg temp dir");
            let xdg_erlang_dir = xdg_dir.path().join("erlang");
            std::fs::create_dir_all(&xdg_erlang_dir).expect("create erlang subdir");
            write_cookie(&xdg_erlang_dir.join(".erlang.cookie"), b"xdgonly");
            let cookie = read_default_with(None, Some(xdg_dir.path().as_os_str()))
                .expect("phase 5: read_default with HOME unset + XDG file should succeed");
            assert_eq!(cookie.as_atom().as_str(), "xdgonly", "phase 5");
        }

        // Phase 6: HOME unset, XDG_CONFIG_HOME set, missing -> ensure_default creates at XDG.
        {
            let xdg_dir = tempfile::tempdir().expect("create xdg temp dir");
            let xdg_erlang_dir = xdg_dir.path().join("erlang");
            let xdg_cookie = xdg_erlang_dir.join(".erlang.cookie");
            assert!(
                !xdg_erlang_dir.exists(),
                "phase 6 sanity: XDG erlang directory absent"
            );
            let cookie = ensure_default_with(None, Some(xdg_dir.path().as_os_str()))
                .expect("phase 6: ensure_default with HOME unset should create at XDG");
            assert!(
                xdg_erlang_dir.is_dir(),
                "phase 6: XDG erlang directory created"
            );
            assert!(xdg_cookie.exists(), "phase 6: cookie created at XDG path");
            let value = cookie.as_atom().as_str();
            assert_eq!(value.len(), 20, "phase 6: 20 chars");
            assert!(
                value.chars().all(|c| c.is_ascii_uppercase()),
                "phase 6: uppercase"
            );
        }

        // Phase 7: HOME unset, XDG_CONFIG_HOME unset -> NoHomeAndNoXdg.
        {
            let err = read_default_with(None, None)
                .expect_err("phase 7: read_default should fail with no HOME or XDG");
            assert!(
                matches!(err, CookieError::NoHomeAndNoXdg),
                "phase 7: expected NoHomeAndNoXdg from read_default, got {err:?}"
            );
            let err = ensure_default_with(None, None)
                .expect_err("phase 7: ensure_default should fail with no HOME or XDG");
            assert!(
                matches!(err, CookieError::NoHomeAndNoXdg),
                "phase 7: expected NoHomeAndNoXdg from ensure_default, got {err:?}"
            );
            let err = read_default_ignore_perms_with(None, None)
                .expect_err("phase 7: read_default_ignore_perms should fail with no HOME or XDG");
            assert!(
                matches!(err, CookieError::NoHomeAndNoXdg),
                "phase 7: expected NoHomeAndNoXdg from read_default_ignore_perms, got {err:?}"
            );
        }

        // Phase 8 (Unix): HOME set, bad-perms (0o644) cookie at HOME.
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
            let err = read_default_with(Some(dir.path().as_os_str()), None)
                .expect_err("phase 8: read_default should reject 0o644");
            assert!(
                matches!(err, CookieError::BadPermissions { .. }),
                "phase 8: expected BadPermissions from read_default, got {err:?}"
            );
            let cookie = read_default_ignore_perms_with(Some(dir.path().as_os_str()), None)
                .expect("phase 8: read_default_ignore_perms must skip bad perms");
            assert_eq!(cookie.as_atom().as_str(), "laxperms", "phase 8");
        }
    }
}
