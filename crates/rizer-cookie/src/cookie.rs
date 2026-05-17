//! `Cookie` newtype and the public read / create entry points.

use std::path::Path;

use rand::Rng as _;
use rizer_symbols::Atom;

use crate::error::{CookieError, FileKind};

/// An Erlang authentication cookie.
///
/// Newtype wrapping an [`Atom`] so consumers cannot accidentally
/// compare a cookie against an unrelated atom. The underlying
/// `Atom` is recoverable via [`Cookie::as_atom`] / [`Cookie::into_atom`]
/// for the dist-protocol crate that needs to send it on the wire.
///
/// Cookies are only constructed by reading them through
/// [`read_default`] or [`read_from_path`] -- there is no public
/// `from_str`-shaped constructor in v0.1. See the scope-doc
/// open questions for the rationale and the future
/// `trusted_from_str` shape.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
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

impl std::fmt::Display for Cookie {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Cookies are an authentication secret; never print the
        // body in Display. Debug renders the wrapped atom for
        // dev-time inspection.
        f.write_str("Cookie(<redacted>)")
    }
}

/// Read the cookie from `$HOME/.erlang.cookie`.
///
/// Validates owner-only permissions (Unix) and OTP-equivalent
/// content rules. See [`CookieError`] for the typed reject paths.
pub fn read_default() -> Result<Cookie, CookieError> {
    use std::env::{self, VarError};
    use std::io;

    let home = env::var("HOME").map_err(|e| match e {
        VarError::NotPresent => CookieError::NotFound,
        VarError::NotUnicode(_) => CookieError::Io {
            source: io::Error::new(io::ErrorKind::InvalidData, "HOME contains non-UTF-8"),
        },
    })?;

    let path = std::path::PathBuf::from(home).join(".erlang.cookie");
    read_from_path(&path)
}

/// Read the cookie from an explicit filesystem path.
///
/// Same validation as [`read_default`], but from the supplied
/// path. Used by tests and by callers that already have the path
/// (release deployments, container setups, override flags).
pub fn read_from_path(path: &Path) -> Result<Cookie, CookieError> {
    // 1. Stat the path WITHOUT following symlinks first, so a symlink
    //    is reported as `FileKind::Symlink` rather than silently
    //    resolved to its target. (`fs::metadata` follows symlinks,
    //    which would make `is_symlink()` always false on the result.)
    let lmeta = std::fs::symlink_metadata(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            CookieError::NotFound
        } else {
            CookieError::Io { source: e }
        }
    })?;
    if lmeta.file_type().is_symlink() {
        return Err(CookieError::NotRegularFile {
            kind: FileKind::Symlink,
        });
    }

    // 2. Now follow symlinks (there are none, after the above check)
    //    and verify the target is a regular file. Note: there is a
    //    small TOCTOU window here -- the file could be swapped between
    //    the symlink_metadata and metadata calls. In practice the
    //    cookie file is owned by the user running our process, and an
    //    attacker who can swap it can already do worse, so we accept
    //    the window.
    let metadata = std::fs::metadata(path).map_err(|e| CookieError::Io { source: e })?;
    let ft = metadata.file_type();
    if !ft.is_file() {
        let kind = classify_file_type(ft);
        return Err(CookieError::NotRegularFile { kind });
    }

    // 3. Unix: validate owner-only permissions.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode();
        if mode & 0o077 != 0 {
            return Err(CookieError::BadPermissions { mode });
        }
    }

    // 4. Read file contents.
    let bytes = std::fs::read(path).map_err(|e| CookieError::Io { source: e })?;

    // 5. Validate body per OTP check_cookie/check_cookie1 rules.
    let body = validate_cookie_bytes(&bytes)?;

    // 6. Construct Atom from body bytes.
    let atom = Atom::from_utf8(&body).map_err(|source| CookieError::AtomConstruction { source })?;

    // 7. Wrap and return.
    Ok(Cookie(atom))
}

/// Read `$HOME/.erlang.cookie` if it exists; create it if it does not.
///
/// Matches OTP's `auth:read_cookie/0` semantics: when `$HOME/.erlang.cookie`
/// returns `enoent`, OTP calls `create_cookie/1` and then re-reads the
/// file. This function does the same. The generated cookie is 20 uppercase
/// ASCII letters (`A-Z`), identical to OTP's `random_cookie/3` output
/// alphabet, but produced by a CSPRNG rather than OTP's LCG.
///
/// File permissions are set to `0o400` (owner read-only) on Unix,
/// matching `auth.erl`'s `make_info/1`. If the parent directory does
/// not exist, [`CookieError::Io`] is returned.
///
/// `create_at_path` uses `std::fs::write`, which truncates and
/// overwrites any existing file. If another process created the
/// file in the TOCTOU window between the initial `read_default`
/// and `create_at_path`, our write wins and the subsequent
/// `read_default` returns the cookie we just wrote (not the
/// other process's). OTP's `auth:read_cookie/0` has the same
/// window, and the mitigation is the same: the cookie file
/// belongs to the owner who can already do worse if they can
/// swap files under us.
pub fn ensure_default() -> Result<Cookie, CookieError> {
    match read_default() {
        Ok(cookie) => return Ok(cookie),
        Err(CookieError::NotFound) => {}
        Err(e) => return Err(e),
    }
    // Cookie file missing: create it at $HOME/.erlang.cookie.
    let home = std::env::var("HOME").map_err(|e| match e {
        std::env::VarError::NotPresent => CookieError::NotFound,
        std::env::VarError::NotUnicode(_) => CookieError::Io {
            source: std::io::Error::new(std::io::ErrorKind::InvalidData, "HOME contains non-UTF-8"),
        },
    })?;
    let path = std::path::PathBuf::from(home).join(".erlang.cookie");
    create_at_path(&path)?;
    // Re-read to go through the normal validation path.
    read_default()
}

/// Write a fresh cookie to `path`, set mode `0o400`, and return the cookie.
///
/// The generated cookie is 20 uppercase letters (`A-Z`) produced by the
/// thread-local CSPRNG. This is OTP's `create_cookie/1` output alphabet
/// but with a cryptographically strong RNG instead of OTP's LCG.
///
/// Errors on any filesystem failure. Does not check whether `path`
/// already exists -- callers that want read-or-create semantics should
/// use [`ensure_default`].
pub fn create_at_path(path: &Path) -> Result<Cookie, CookieError> {
    let cookie_str = gen_cookie_string();
    write_cookie_file(path, cookie_str.as_bytes())?;
    // Parse through the normal reader to get the Cookie value and to
    // double-check our own output.
    read_from_path(path)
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

/// Write `content` to `path` and set Unix mode `0o400`.
fn write_cookie_file(path: &Path, content: &[u8]) -> Result<(), CookieError> {
    std::fs::write(path, content).map_err(|e| CookieError::Io { source: e })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o400))
            .map_err(|e| CookieError::Io { source: e })?;
    }
    Ok(())
}

/// Classify a non-regular file type for error reporting.
fn classify_file_type(ft: std::fs::FileType) -> FileKind {
    if ft.is_symlink() {
        return FileKind::Symlink;
    }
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
fn validate_cookie_bytes(bytes: &[u8]) -> Result<Vec<u8>, CookieError> {
    let mut body: Vec<u8> = Vec::new();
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
                0x20..=0x7E => body.push(byte),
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

    if body.is_empty() {
        return Err(CookieError::EmptyCookie);
    }

    Ok(body)
}
