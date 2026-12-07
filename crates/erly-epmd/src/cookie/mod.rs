//! Read, validate, and create Erlang authentication cookies.
//!
//! Erlang nodes authenticate each other by sharing a secret cookie:
//! a short ASCII string stored in a file named `.erlang.cookie`. This
//! crate locates that file using the same path search OTP uses,
//! validates its permissions and content by OTP's rules, and exposes
//! the value as a [`Cookie`] wrapping an [`erly_symbols::Atom`]. It
//! can also create a fresh random cookie file when one is missing.
//!
//! ## Quick start
//!
//! ```
//! use std::fs;
//!
//! let path = std::env::temp_dir().join("erly-epmd-cookie-doctest.txt");
//! fs::write(&path, b"ABCDEFGHIJKLMNOPQRSTUVWXYZ\n").unwrap();
//!
//! #[cfg(unix)]
//! {
//!     use std::os::unix::fs::PermissionsExt;
//!     let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
//! }
//!
//! let cookie = erly_epmd::cookie::read_from_path(&path).unwrap();
//! assert_eq!(cookie.as_atom().as_str(), "ABCDEFGHIJKLMNOPQRSTUVWXYZ");
//!
//! let _ = fs::remove_file(&path);
//! ```
//!
//! ## Background
//!
//! When two Erlang nodes connect they prove shared knowledge of a
//! secret: the *cookie*, a short ASCII string stored in a file named
//! `.erlang.cookie`. The cookie itself is never transmitted; the
//! distribution handshake sends a challenge and a digest derived from
//! the cookie, so a peer that computes the expected reply knows the
//! secret. Every node reads its cookie from a file at startup,
//! conventionally `$HOME/.erlang.cookie`. OTP enforces two invariants
//! on that file: it must be a regular file with owner-only permissions
//! (Unix mode bits clear of group and other), and its content must be
//! a non-empty run of printable ASCII characters (`0x20..=0x7E`)
//! optionally followed by trailing whitespace. A node that finds a
//! malformed cookie refuses to start the distribution protocol. This
//! crate applies OTP's `auth.erl` checks so Rust tooling arrives at
//! the same accept or reject verdict OTP would.
//!
//! If you are coming from Rust: the cookie is essentially a shared
//! password held in a well-known file. OTP's permission check exists
//! because any process on the machine that can read the file can
//! impersonate the node; owner-only mode is the trust boundary.
//!
//! ## Main entry points
//!
//! - [`Cookie`] - newtype over [`erly_symbols::Atom`]. Construct it
//!   through one of the readers below; recover the underlying atom
//!   via [`Cookie::as_atom`] or [`Cookie::into_atom`] when passing it
//!   to the distribution layer.
//! - [`read_default`] - locate and read the cookie using OTP's
//!   two-tier path search (`$HOME/.erlang.cookie`, falling back to
//!   the XDG config path).
//! - [`read_from_path`] - read the cookie from an explicit filesystem
//!   path. Use this for container setups, release deployments, or
//!   override flags that materialise the cookie to a known file.
//! - [`read_default_ignore_perms`] / [`read_from_path_ignore_perms`] -
//!   the same readers with Unix permission enforcement skipped. Use
//!   when a bad-permission condition has already been detected and
//!   the caller wants the value for a warn-and-continue policy.
//! - [`ensure_default`] - read-or-create: returns the existing cookie
//!   if one is found, otherwise generates a fresh 20-character
//!   cookie, writes it with mode `0o400`, and returns it. Mirrors
//!   OTP's `auth:read_cookie/0`.
//! - [`create_at_path`] - unconditionally write a fresh cookie to a
//!   given path, creating missing parent directories first. Building
//!   block for [`ensure_default`]; also useful for tooling that
//!   provisions nodes.
//! - [`CookieError`] / [`FileKind`] - typed error variants for each
//!   OTP-equivalent reject path (missing file, wrong type, bad
//!   permissions, empty body, non-printable byte, no resolvable home
//!   directory).
//!
//! ## Related crates
//!
//! - [`erly_symbols`] - the [`erly_symbols::Atom`] type [`Cookie`]
//!   wraps.
//! - `erly-dist` - the distribution protocol codec; consumes the
//!   cookie atom during the handshake.
//!
//! ## Runtime stance and limitations
//!
//! Sync file I/O at the public surface. No async runtime, no
//! threads, no logging. [`Cookie`] is `Send + Sync + 'static`. Every
//! operation performs its file I/O synchronously on the calling
//! thread, so an async caller that cannot afford a blocked worker
//! should dispatch these calls onto a blocking pool (for example
//! `tokio::task::spawn_blocking`). Each operation is a one-shot file
//! read, file write, or path search, so the blocked window is short
//! in the common case.
//!
//! Path search covers Linux: `$HOME/.erlang.cookie` and the XDG
//! config path (`$XDG_CONFIG_HOME/erlang/` or `$HOME/.config/erlang/`).
//! macOS and Windows XDG-equivalent resolution is not implemented;
//! callers on those platforms should compute the platform path
//! themselves and use [`read_from_path`].
//!
//! The cookie value cannot be constructed from an in-memory string:
//! every constructor goes through a file so the OTP content checks
//! cannot be bypassed. Callers with a cookie from a flag or
//! environment variable should pass it directly to the distribution
//! layer as an [`erly_symbols::Atom`].

#[allow(clippy::module_inception)]
mod cookie;
mod error;

pub use cookie::{
    Cookie, create_at_path, ensure_default, ensure_default_with, read_default,
    read_default_ignore_perms, read_default_ignore_perms_with, read_default_with, read_from_path,
    read_from_path_ignore_perms,
};
pub use error::{CookieError, FileKind};

// `Cookie::as_atom` hands back an `Atom`, and
// `CookieError::AtomConstruction` sources an `AtomError`.
pub use erly_symbols::{Atom, AtomError};
