//! `public_key:cacerts_get/0`, `cacerts_load/0,1`, and `cacerts_clear/0` --
//! the OS trust-store surface that `ssl`'s `{cacerts, public_key:cacerts_get()}`
//! (and the OTP-25 `verify_peer` defaults) depend on.
//!
//! ## What this implements
//!
//! - `public_key:cacerts_get/0 -> [#cert{}]` -- the OS CA bundle as a list of
//!   `combined_cert()` records (`{cert, Der, OtpCert}`). Loads lazily on first
//!   call and caches the result process-wide (OTP caches in a `persistent_term`;
//!   DREAM uses a static cache of the raw DERs and rebuilds the record list per
//!   call, sidestepping any cross-call `Term` lifetime concern).
//! - `public_key:cacerts_load/0 -> ok | {error, Reason}` -- (re)load from the
//!   platform default paths and refresh the cache.
//! - `public_key:cacerts_load/1 -> ok | {error, Reason}` -- (re)load from an
//!   explicit list of file/dir paths, tried in order. This is the testable seam
//!   (matches OTP's `load([Path | _])`).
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
//! 1. `/etc/ssl/certs/ca-certificates.crt`     (Debian, Ubuntu, Gentoo)
//! 2. `/etc/pki/tls/certs/ca-bundle.crt`        (Fedora, RHEL 6, Amazon Linux)
//! 3. `/etc/ssl/ca-bundle.pem`                  (OpenSUSE)
//! 4. `/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem` (CentOS, RHEL 7)
//! 5. `/etc/ssl/cert.pem`                       (Alpine Linux)
//!
//! plus the `/etc/ssl/certs` directory form (`load_from_files/1`, `*.pem`).
//!
//! Non-Linux OS trust stores (Windows cert store, macOS keychain export) are an
//! honest `{error, {enotsup, _}}` from `cacerts_load/0` -- promote per consumer.

use std::path::Path;
use std::sync::OnceLock;
use std::sync::RwLock;

use dreamvm_error::Exception;
use dreamvm_term::Term;
use erly_symbols::Atom;

use crate::pki::{cert_ders_from_pem, combined_cert_from_der, t_list};

// ---------------------------------------------------------------------------
// Cache
// ---------------------------------------------------------------------------

/// Process-wide cache of the loaded CA DERs.
///
/// `None` == not yet loaded (the `not_loaded` sentinel in OTP's `get/0`).
/// `Some(ders)` == loaded (possibly empty, but `load` rejects an empty result
/// as `{error, no_cacerts_found}`, so a cached `Some` is always non-empty).
///
/// Caching the DERs rather than the `[#cert{}]` `Term`s keeps the cache free of
/// any in-VM heap reference: each `cacerts_get/0` rebuilds the record list from
/// the DER bytes, which decode cheaply relative to a TLS handshake.
fn cache() -> &'static RwLock<Option<Vec<Vec<u8>>>> {
    static CACHE: OnceLock<RwLock<Option<Vec<Vec<u8>>>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(None))
}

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
    // Directory form. `load_from_files/1` folds `*.pem` under this dir; DREAM
    // reads every regular file in it (see `load_from_dir`). Listed last so the
    // single-file bundles win when present, matching OTP's typical Linux box.
    "/etc/ssl/certs",
];

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

/// Read + decode a single bundle file into a `Vec` of cert DERs.
///
/// `Ok(ders)` (possibly empty) on a readable file; `Err(())` if the file
/// cannot be read. OTP: `load_from_file/1` (`{ok, Binary} = file:read_file`,
/// then `decode_result`).
///
/// OTP's `decode_result/1` folds with `lists:foldl(fun(C, Acc) -> [C|Acc])`,
/// which REVERSES the bundle's source order. `cacerts_get/0` therefore returns
/// the certs in reverse-of-file order; we reverse here to match byte-for-byte
/// (probed against OTP 29.0.1: a `[CA-One, CA-Two]` bundle yields
/// `[#cert{CA-Two}, #cert{CA-One}]`).
fn load_from_file(path: &Path) -> Result<Vec<Vec<u8>>, ()> {
    let bytes = std::fs::read(path).map_err(|_| ())?;
    let mut ders = certs_ders(&bytes);
    ders.reverse();
    Ok(ders)
}

/// Read every regular file in a directory and concatenate the cert DERs.
///
/// OTP: `load_from_files/1` folds `filelib:fold_files(Path, ".*\.pem", ...)`.
/// DREAM reads each regular entry (the `.pem` filter is an optimisation, not a
/// correctness boundary -- non-PEM files yield zero certs and are harmless).
fn load_from_dir(path: &Path) -> Result<Vec<Vec<u8>>, ()> {
    let entries = std::fs::read_dir(path).map_err(|_| ())?;
    let mut ders: Vec<Vec<u8>> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_file()
            && let Ok(bytes) = std::fs::read(&p)
        {
            ders.extend(certs_ders(&bytes));
        }
    }
    Ok(ders)
}

/// Extract the raw cert DERs from a PEM bundle, keeping only certificates whose
/// `otp` form (`pkix_decode_cert(Der, otp)`) decodes -- exactly the set OTP's
/// `decode_result/1` retains (the `try/catch` drops a cert that fails to
/// decode). This keeps the cached count equal to the `cacerts_get/0` length.
fn certs_ders(pem: &[u8]) -> Vec<Vec<u8>> {
    cert_ders_from_pem(pem)
        .into_iter()
        .filter(|der| combined_cert_from_der(der).is_some())
        .collect()
}

/// Load the trust store from `paths`, tried in order. Stops at the first path
/// that yields >= 1 cert. OTP: `load([Path | Paths], Error)`.
///
/// Returns `Ok(ders)` (always non-empty) or `Err(reason_term)` where `reason`
/// is `no_cacerts_found` (a readable path had no certs / all readable paths
/// were empty) or `enoent` (no path was readable).
fn load_paths(paths: &[&str]) -> Result<Vec<Vec<u8>>, Term> {
    // OTP threads `{error, enoent}` as the default reason for `load/1` and
    // `{error, no_cacerts_found}` for `load/0`. We track whether any path was
    // readable to distinguish them.
    let mut any_readable = false;

    for &p in paths {
        let path = Path::new(p);
        let read = if path.is_dir() {
            load_from_dir(path)
        } else if path.is_file() {
            load_from_file(path)
        } else {
            // Follow a symlink target's type (OTP `dir_or_file/1` resolves the
            // link). `is_dir`/`is_file` already follow symlinks via `metadata`.
            Err(())
        };

        if let Ok(ders) = read {
            any_readable = true;
            if !ders.is_empty() {
                return Ok(ders);
            }
            // Readable but empty: OTP keeps trying the next path, carrying the
            // running error forward.
        }
    }

    if any_readable {
        Err(atom("no_cacerts_found"))
    } else {
        Err(atom("enoent"))
    }
}

/// Default-path load. OTP: `load/0` (Linux branch).
fn load_default() -> Result<Vec<Vec<u8>>, Term> {
    // On a non-Linux host the trust-store layout differs; we only support the
    // Linux paths natively. OTP returns `{error, {enotsup, Os}}` for an
    // unsupported OS -- we mirror the *shape* with a generic enotsup tuple.
    if cfg!(target_os = "linux") {
        load_paths(LINUX_PATHS)
    } else {
        Err(Term::tuple(vec![atom("enotsup"), atom("os")]))
    }
}

/// Run a load, and on success update the cache. Returns `ok | {error, Reason}`.
fn do_load(result: Result<Vec<Vec<u8>>, Term>) -> Term {
    match result {
        Ok(ders) => {
            *cache().write().expect("cacerts cache poisoned") = Some(ders);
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
    if let Some(ders) = cache().read().expect("cacerts cache poisoned").as_ref() {
        return Ok(ders_to_cert_list(ders));
    }

    // Slow path: load the default paths and cache.
    match load_default() {
        Ok(ders) => {
            let list = ders_to_cert_list(&ders);
            *cache().write().expect("cacerts cache poisoned") = Some(ders);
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

/// `public_key:cacerts_load(Paths) -> ok | {error, Reason}`.
///
/// (Re)load from an explicit list of file/dir paths, tried in order, and
/// refresh the cache. `Paths` is a list of `file:filename_all()` -- charlists
/// or binaries. OTP: `public_key:cacerts_load/1` -> `pubkey_os_cacerts:load/1`.
#[dreamvm_bif_macro::bif(module = "public_key", name = "cacerts_load", arity = 1, cost = 50)]
pub fn bif_cacerts_load_1(paths_term: Term) -> Result<Term, Exception> {
    let paths = match parse_path_list(&paths_term) {
        Some(p) => p,
        None => return Err(Exception::error(Term::atom(atom_badarg()))),
    };
    let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
    // `load/1` seeds its running error as `{error, enoent}` (OTP default).
    Ok(do_load(load_paths(&refs)))
}

/// `public_key:cacerts_clear() -> boolean()`.
///
/// Drop the cache. `true` if a cache was present, `false` otherwise.
/// OTP: `public_key:cacerts_clear/0` -> `pubkey_os_cacerts:clear/0`
/// (`persistent_term:erase` returns whether the key existed).
#[dreamvm_bif_macro::bif(module = "public_key", name = "cacerts_clear", arity = 0, cost = 5)]
pub fn bif_cacerts_clear_0() -> Result<Term, Exception> {
    let had = cache()
        .write()
        .expect("cacerts cache poisoned")
        .take()
        .is_some();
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

/// Parse a list of `file:filename_all()` (charlist or binary) into `String`s.
/// Returns `None` if any element is not a valid path term (-> `badarg`).
fn parse_path_list(term: &Term) -> Option<Vec<String>> {
    use dreamvm_term::ReprView;
    let mut out: Vec<String> = Vec::new();
    let mut cur = term.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(head, tail) => {
                out.push(parse_one_path(head)?);
                cur = tail.clone();
            }
            _ => return None,
        }
    }
}

/// Parse a single `file:filename_all()` element: a binary (UTF-8 bytes) or a
/// charlist (list of code points).
fn parse_one_path(term: &Term) -> Option<String> {
    use dreamvm_term::ReprView;
    match term.view() {
        ReprView::Binary(b) => String::from_utf8(b.to_vec()).ok(),
        ReprView::Nil => Some(String::new()),
        ReprView::Cons(_, _) => {
            let mut s = String::new();
            let mut cur = term.clone();
            loop {
                match cur.view() {
                    ReprView::Nil => return Some(s),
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

fn atom_badarg() -> Atom {
    Atom::from_utf8(b"badarg").expect("ascii")
}
