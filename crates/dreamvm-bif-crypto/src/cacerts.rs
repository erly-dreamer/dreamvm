//! `public_key:cacerts_get/0`, `cacerts_load/0,1`, and `cacerts_clear/0` --
//! the OS trust-store surface that `ssl`'s `{cacerts, public_key:cacerts_get()}`
//! (and the OTP-25 `verify_peer` defaults) depend on.
//!
//! ## What this implements
//!
//! - `public_key:cacerts_get/0 -> [#cert{}]` -- the OS CA bundle as a list of
//!   `combined_cert()` records (`{cert, Der, OtpCert}`). Loads lazily on first
//!   call and caches the raw DER bytes for the current VM. The record list is
//!   rebuilt for each call so cached state never retains a process-heap term.
//! - `public_key:cacerts_load/0 -> ok | {error, Reason}` -- (re)load from the
//!   platform default paths and refresh the cache.
//! - `public_key:cacerts_load/1 -> ok | {error, Reason}` -- (re)load from an
//!   explicit file or directory path.
//! - `public_key:cacerts_clear/0 -> boolean()` -- drop the cache; `true` if a
//!   cache was present, `false` otherwise.
//!
//! ## OTP reference
//!
//! `lib/public_key/src/pubkey_os_cacerts.erl` (`get/0`, `load/0`, `load/1`,
//! `clear/0`, `decode_result/1`, `load_from_files/1`, `linux_paths/0`) and
//! `lib/public_key/src/public_key.erl` (`cacerts_get/0` -> `pubkey_os_cacerts:get/0`,
//! `cacerts_load/0,1`, `cacerts_clear/0`). Each `#cert{}` is
//! `{cert, Der, public_key:pkix_decode_cert(Der, otp)}` -- the `der` field is
//! the raw DER binary and the `otp` field is the `'OTPCertificate'` record,
//! probed against OTP 29.0.1 (`tuple_size(Cert) == 3`, tag `cert`;
//! `element(1, OtpCert) == 'OTPCertificate'`, arity 4).
//!
//! ## Platform paths (Linux)
//!
//! `pubkey_os_cacerts:linux_paths/0`, tried in order:
//!
//! - `/etc/ssl/certs/ca-certificates.crt` (Debian, Ubuntu, Gentoo)
//! - `/etc/pki/tls/certs/ca-bundle.crt` (Fedora, RHEL 6, Amazon Linux)
//! - `/etc/ssl/ca-bundle.pem` (OpenSUSE)
//! - `/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem` (CentOS, RHEL 7)
//! - `/etc/ssl/cert.pem` (Alpine Linux)
//!
//! Non-Linux OS trust stores (Windows cert store, macOS keychain export) are an
//! `{error, {enotsup, _}}` from `cacerts_load/0` -- promote per consumer.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;

use dreamvm_error::Exception;
use dreamvm_resources::cacerts_cache::CaCertsCache;
use dreamvm_term::Term;
use erly_symbols::Atom;

use crate::pki::{cert_ders_from_pem, combined_cert_from_der, t_list};

// ---------------------------------------------------------------------------
// Atom helpers
// ---------------------------------------------------------------------------

fn atom_ok() -> Term {
    Term::atom(Atom::from_utf8(b"ok").expect("ascii"))
}
fn atom_error() -> Atom {
    Atom::from_utf8(b"error").expect("ascii")
}
fn error_tuple(reason: Term) -> Term {
    Term::tuple(vec![Term::atom(atom_error()), reason])
}
fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("ascii atom"))
}

// ---------------------------------------------------------------------------
// Platform default paths
// ---------------------------------------------------------------------------

/// Linux default CA bundle search order. OTP: `pubkey_os_cacerts:linux_paths/0`.
const LINUX_PATHS: &[&str] = &[
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/ssl/cert.pem",
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_default_paths_match_otp_29() {
        assert_eq!(
            LINUX_PATHS,
            [
                "/etc/ssl/certs/ca-certificates.crt",
                "/etc/pki/tls/certs/ca-bundle.crt",
                "/etc/ssl/ca-bundle.pem",
                "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
                "/etc/ssl/cert.pem",
            ]
        );
    }
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum LoadFailure {
    Enoent,
    NoCaCertsFound,
}

impl LoadFailure {
    fn term(self) -> Term {
        match self {
            Self::Enoent => atom("enoent"),
            Self::NoCaCertsFound => atom("no_cacerts_found"),
        }
    }
}

/// Read and decode one bundle file into a non-empty set of certificate DERs.
///
/// OTP's `load_from_file/1` catches read, PEM, and empty-store failures as
/// `{error, enoent}`. `decode_result/1` drops invalid certificate DERs one at a
/// time and prepends each surviving certificate.
fn load_from_file(path: &Path) -> Result<Vec<Vec<u8>>, LoadFailure> {
    let bytes = std::fs::read(path).map_err(|_| LoadFailure::Enoent)?;
    let mut ders = certs_ders(&bytes).map_err(|()| LoadFailure::Enoent)?;
    if ders.is_empty() {
        return Err(LoadFailure::Enoent);
    }
    ders.reverse();
    Ok(ders)
}

/// Read the matching regular files in a directory using OTP's fold contract.
///
/// `filelib:fold_files(Path, ".*\.pem", false, ...)` matches `.pem` anywhere
/// in the basename, does not recurse, and evaluates `FileCerts ++ Acc`. A read,
/// PEM, or certificate-decode failure skips that whole file. An empty final
/// accumulator returns `no_cacerts_found`.
fn load_from_dir(path: &Path) -> Result<Vec<Vec<u8>>, LoadFailure> {
    let entries = std::fs::read_dir(path).map_err(|_| LoadFailure::NoCaCertsFound)?;
    let mut ders: Vec<Vec<u8>> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() || !pem_basename_matches(&entry.file_name()) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&p) else {
            continue;
        };
        let Ok(mut file_ders) = directory_certs_ders(&bytes) else {
            continue;
        };
        if !file_ders.is_empty() {
            file_ders.extend(ders);
            ders = file_ders;
        }
    }
    if ders.is_empty() {
        Err(LoadFailure::NoCaCertsFound)
    } else {
        Ok(ders)
    }
}

fn pem_basename_matches(name: &OsString) -> bool {
    name.as_encoded_bytes()
        .windows(4)
        .any(|window| window == b".pem")
}

/// Extract the raw cert DERs from a PEM bundle, dropping only certificates
/// whose OTP record form cannot be decoded.
fn certs_ders(pem: &[u8]) -> Result<Vec<Vec<u8>>, ()> {
    Ok(cert_ders_from_pem(pem)?
        .into_iter()
        .filter(|der| combined_cert_from_der(der).is_some())
        .collect())
}

/// Decode one directory entry. Unlike the direct-file path, OTP's list
/// comprehension abandons the whole file when any certificate DER is invalid.
fn directory_certs_ders(pem: &[u8]) -> Result<Vec<Vec<u8>>, ()> {
    let ders = cert_ders_from_pem(pem)?;
    if ders.iter().all(|der| combined_cert_from_der(der).is_some()) {
        Ok(ders)
    } else {
        Err(())
    }
}

/// Try paths in order, carrying OTP's last concrete error forward.
fn load_paths<'a>(
    paths: impl IntoIterator<Item = &'a Path>,
    default_failure: LoadFailure,
) -> Result<Vec<Vec<u8>>, Term> {
    let mut failure = default_failure;

    for path in paths {
        let read = if path.is_dir() {
            load_from_dir(path)
        } else if path.is_file() {
            load_from_file(path)
        } else {
            // `dir_or_file/1` preserves the current error for a missing path.
            continue;
        };

        match read {
            Ok(ders) => return Ok(ders),
            Err(current) => failure = current,
        }
    }

    Err(failure.term())
}

/// Default-path load. OTP: `load/0` (Linux branch).
fn load_default() -> Result<Vec<Vec<u8>>, Term> {
    // On a non-Linux host the trust-store layout differs; we only support the
    // Linux paths natively. OTP returns `{error, {enotsup, Os}}` for an
    // unsupported OS -- we mirror the *shape* with a generic enotsup tuple.
    if cfg!(target_os = "linux") {
        load_paths(
            LINUX_PATHS.iter().map(|path| Path::new(*path)),
            LoadFailure::NoCaCertsFound,
        )
    } else {
        Err(Term::tuple(vec![atom("enotsup"), atom("os")]))
    }
}

/// Run a load, and on success update the cache. Returns `ok | {error, Reason}`.
fn do_load(result: Result<Vec<Vec<u8>>, Term>) -> Term {
    match result {
        Ok(ders) => {
            dreamvm_resources::vm_settings::with_current_cacerts(|cache| cache.replace(ders));
            atom_ok()
        }
        Err(reason) => error_tuple(reason),
    }
}

// ---------------------------------------------------------------------------
// BIFs
// ---------------------------------------------------------------------------

/// `public_key:cacerts_get() -> [#cert{}]`.
///
/// Loads lazily on first call (via `load_default`). On a load failure OTP
/// `erlang:error({failed_load_cacerts, Reason})`; DREAM raises the same shape
/// (an `error`-class exception carrying `{failed_load_cacerts, Reason}`).
///
/// OTP: `public_key:cacerts_get/0` -> `pubkey_os_cacerts:get/0`.
#[dreamvm_bif_macro::bif(module = "public_key", name = "cacerts_get", arity = 0, cost = 50)]
pub fn bif_cacerts_get_0() -> Result<Term, Exception> {
    // Fast path: already cached.
    if let Some(ders) = dreamvm_resources::vm_settings::with_current_cacerts(CaCertsCache::snapshot)
    {
        return Ok(ders_to_cert_list(&ders));
    }

    // Slow path: load the default paths and cache.
    match load_default() {
        Ok(ders) => {
            let list = ders_to_cert_list(&ders);
            dreamvm_resources::vm_settings::with_current_cacerts(|cache| cache.replace(ders));
            Ok(list)
        }
        Err(reason) => {
            // OTP: erlang:error({failed_load_cacerts, conv_error_reason(Reason)}).
            let value = Term::tuple(vec![atom("failed_load_cacerts"), reason]);
            Err(Exception::error(value))
        }
    }
}

/// `public_key:cacerts_load() -> ok | {error, Reason}`.
///
/// (Re)load from the platform default paths and refresh the cache.
/// OTP: `public_key:cacerts_load/0` -> `pubkey_os_cacerts:load/0`.
#[dreamvm_bif_macro::bif(module = "public_key", name = "cacerts_load", arity = 0, cost = 50)]
pub fn bif_cacerts_load_0() -> Result<Term, Exception> {
    Ok(do_load(load_default()))
}

/// `public_key:cacerts_load(Path) -> ok | {error, Reason}`.
///
/// (Re)load from an explicit file or directory and refresh the cache. `Path`
/// is one `file:filename_all()` -- a charlist or binary. OTP's public wrapper
/// passes it as the sole entry to `pubkey_os_cacerts:load/1`.
#[dreamvm_bif_macro::bif(module = "public_key", name = "cacerts_load", arity = 1, cost = 50)]
pub fn bif_cacerts_load_1(path_term: Term) -> Result<Term, Exception> {
    let path = match parse_one_path(&path_term) {
        Some(path) => path,
        None => return Err(Exception::error(Term::atom(atom_badarg()))),
    };
    Ok(do_load(load_paths(
        std::iter::once(path.as_path()),
        LoadFailure::Enoent,
    )))
}

/// `public_key:cacerts_clear() -> boolean()`.
///
/// Drop the cache. `true` if a cache was present, `false` otherwise.
/// OTP: `public_key:cacerts_clear/0` -> `pubkey_os_cacerts:clear/0`
/// (`persistent_term:erase` returns whether the key existed).
#[dreamvm_bif_macro::bif(module = "public_key", name = "cacerts_clear", arity = 0, cost = 5)]
pub fn bif_cacerts_clear_0() -> Result<Term, Exception> {
    let had = dreamvm_resources::vm_settings::with_current_cacerts(CaCertsCache::clear);
    Ok(atom(if had { "true" } else { "false" }))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build the `[#cert{}]` list (`[{cert, Der, OtpCert}]`) from cached DERs.
fn ders_to_cert_list(ders: &[Vec<u8>]) -> Term {
    // Re-run the per-DER record build. A DER that fails to decode here is
    // dropped (it survived `combined_certs_from_pem` at load time, so this is
    // belt-and-braces and effectively never trips).
    let certs: Vec<Term> = ders
        .iter()
        .flat_map(|der| {
            // One DER -> at most one combined cert. Wrap as a degenerate PEM-free
            // path by reusing the record builder directly.
            crate::pki::combined_cert_from_der(der)
        })
        .collect();
    t_list(certs)
}

/// Parse one `file:filename_all()`: a raw filename binary or a Unicode
/// charlist. Unix preserves non-UTF-8 binary paths byte-for-byte.
fn parse_one_path(term: &Term) -> Option<PathBuf> {
    use dreamvm_term::ReprView;
    match term.view() {
        ReprView::Binary(b) => binary_path(b),
        ReprView::Nil => Some(PathBuf::new()),
        ReprView::Cons(_, _) => {
            let mut s = String::new();
            let mut cur = term.clone();
            loop {
                match cur.view() {
                    ReprView::Nil => return Some(PathBuf::from(s)),
                    ReprView::Cons(head, tail) => {
                        match head.view() {
                            ReprView::Int(n) if (0..=0x10FFFF).contains(&n) => {
                                s.push(char::from_u32(n as u32)?);
                            }
                            _ => return None,
                        }
                        cur = tail.clone();
                    }
                    _ => return None,
                }
            }
        }
        _ => None,
    }
}

#[cfg(unix)]
fn binary_path(bytes: &[u8]) -> Option<PathBuf> {
    Some(PathBuf::from(OsString::from_vec(bytes.to_vec())))
}

#[cfg(not(unix))]
fn binary_path(bytes: &[u8]) -> Option<PathBuf> {
    String::from_utf8(bytes.to_vec()).ok().map(PathBuf::from)
}

fn atom_badarg() -> Atom {
    Atom::from_utf8(b"badarg").expect("ascii")
}
