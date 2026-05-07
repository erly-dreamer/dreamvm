//! `Cookie` newtype and the two public read entry points.
//!
//! Implementations stubbed via `todo!`; the wire-rule logic
//! (path resolution, permission check, content validation) lands
//! in the next item per the scope doc DoD.

use std::path::Path;

use rizer_symbols::Atom;

use crate::error::CookieError;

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
    todo!("phase 2 item 13: HOME path resolution + permission + content validation")
}

/// Read the cookie from an explicit filesystem path.
///
/// Same validation as [`read_default`], but from the supplied
/// path. Used by tests and by callers that already have the path
/// (release deployments, container setups, override flags).
pub fn read_from_path(_path: &Path) -> Result<Cookie, CookieError> {
    todo!("phase 2 item 13: cookie file open + permission + content validation")
}
