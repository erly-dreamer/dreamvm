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

use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::async_bif;
use dreamvm_resources::cacerts_cache::CaCertsCache;
use dreamvm_resources::{CancelOnDrop, CancelToken};
use dreamvm_term::{Arena, OffHeapTerm, Term};
use erly_symbols::Atom;
use rustls_pemfile::{Item, read_one_from_slice};

use crate::pki::{combined_cert_from_der, t_list};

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

    #[test]
    fn attributed_call_without_installed_vm_cache_still_traps() {
        struct ClearAttribution;
        impl Drop for ClearAttribution {
            fn drop(&mut self) {
                async_bif::clear_current_pid();
            }
        }

        let node = Atom::from_utf8(b"nonode@nohost").expect("atom");
        let pid = dreamvm_term::Pid::new(erly_symbols::Pid::new(node, 1, 0, 0));
        assert!(dreamvm_resources::vm_settings::current_cacerts().is_none());
        async_bif::set_current_pid(pid);
        let _clear_attribution = ClearAttribution;

        let outcome = schedule_load(|_cancel| Err(WorkerFailure::Load(LoadFailure::Enoent)))
            .expect("blocking work is admitted");
        assert!(
            matches!(outcome, NativeOutcome::Trap(_)),
            "scheduler attribution must prevent synchronous CA filesystem work"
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
    UnsupportedOs,
}

impl LoadFailure {
    fn term(self) -> Term {
        match self {
            Self::Enoent => atom("enoent"),
            Self::NoCaCertsFound => atom("no_cacerts_found"),
            Self::UnsupportedOs => Term::tuple(vec![atom("enotsup"), atom("os")]),
        }
    }
}

enum WorkerFailure {
    Load(LoadFailure),
    Cancelled,
}

struct ValidatedCert {
    der: Vec<u8>,
    record: Option<OffHeapTerm>,
}

struct LoadedCerts {
    certs: Vec<ValidatedCert>,
}

impl LoadedCerts {
    fn split(self) -> (Vec<Vec<u8>>, Vec<OffHeapTerm>) {
        self.certs
            .into_iter()
            .fold((Vec::new(), Vec::new()), |(mut ders, mut records), cert| {
                ders.push(cert.der);
                records.extend(cert.record);
                (ders, records)
            })
    }
}

type WorkerResult<T> = Result<T, WorkerFailure>;

enum PemFailure {
    Malformed,
    Cancelled,
}

/// Read and decode one bundle file into a non-empty set of certificate DERs.
///
/// OTP's `load_from_file/1` catches read, PEM, and empty-store failures as
/// `{error, enoent}`. `decode_result/1` drops invalid certificate DERs one at a
/// time and prepends each surviving certificate.
fn load_from_file(
    path: &Path,
    cancel: &CancelToken,
    keep_records: bool,
) -> WorkerResult<LoadedCerts> {
    if cancel.is_cancelled() {
        return Err(WorkerFailure::Cancelled);
    }
    let bytes = std::fs::read(path).map_err(|_| WorkerFailure::Load(LoadFailure::Enoent))?;
    let mut certs =
        certs_from_pem(&bytes, cancel, keep_records).map_err(|failure| match failure {
            PemFailure::Malformed => WorkerFailure::Load(LoadFailure::Enoent),
            PemFailure::Cancelled => WorkerFailure::Cancelled,
        })?;
    if certs.is_empty() {
        return Err(WorkerFailure::Load(LoadFailure::Enoent));
    }
    certs.reverse();
    Ok(LoadedCerts { certs })
}

/// Read the matching regular files in a directory using OTP's fold contract.
///
/// `filelib:fold_files(Path, ".*\.pem", false, ...)` matches `.pem` anywhere
/// in the basename, does not recurse, and evaluates `FileCerts ++ Acc`. A read,
/// PEM, or certificate-decode failure skips that whole file. An empty final
/// accumulator returns `no_cacerts_found`.
fn load_from_dir(
    path: &Path,
    cancel: &CancelToken,
    keep_records: bool,
) -> WorkerResult<LoadedCerts> {
    if cancel.is_cancelled() {
        return Err(WorkerFailure::Cancelled);
    }
    let entries =
        std::fs::read_dir(path).map_err(|_| WorkerFailure::Load(LoadFailure::NoCaCertsFound))?;
    let mut certs: Vec<ValidatedCert> = Vec::new();
    for entry in entries.flatten() {
        if cancel.is_cancelled() {
            return Err(WorkerFailure::Cancelled);
        }
        let p = entry.path();
        if !p.is_file() || !pem_basename_matches(&entry.file_name()) {
            continue;
        }
        let Ok(bytes) = std::fs::read(&p) else {
            continue;
        };
        let mut file_certs = match directory_certs_from_pem(&bytes, cancel, keep_records) {
            Ok(certs) => certs,
            Err(PemFailure::Malformed) => continue,
            Err(PemFailure::Cancelled) => return Err(WorkerFailure::Cancelled),
        };
        if !file_certs.is_empty() {
            file_certs.extend(certs);
            certs = file_certs;
        }
    }
    if certs.is_empty() {
        Err(WorkerFailure::Load(LoadFailure::NoCaCertsFound))
    } else {
        Ok(LoadedCerts { certs })
    }
}

fn pem_basename_matches(name: &OsString) -> bool {
    name.as_encoded_bytes()
        .windows(4)
        .any(|window| window == b".pem")
}

/// Extract the raw cert DERs from a PEM bundle, dropping only certificates
/// whose OTP record form cannot be decoded.
fn cert_ders_from_pem(pem: &[u8], cancel: &CancelToken) -> Result<Vec<Vec<u8>>, PemFailure> {
    let mut out = Vec::new();
    let mut remaining = pem;
    loop {
        if cancel.is_cancelled() {
            return Err(PemFailure::Cancelled);
        }
        match read_one_from_slice(remaining) {
            Ok(None) => return Ok(out),
            Err(_) => return Err(PemFailure::Malformed),
            Ok(Some((item, rest))) => {
                remaining = rest;
                if let Item::X509Certificate(cert) = item {
                    out.push(cert.as_ref().to_vec());
                }
            }
        }
    }
}

fn validated_cert(der: Vec<u8>, keep_record: bool) -> Option<ValidatedCert> {
    let record = combined_cert_from_der(&der)?;
    Some(ValidatedCert {
        der,
        record: keep_record.then(|| OffHeapTerm::detach(&record)),
    })
}

fn certs_from_pem(
    pem: &[u8],
    cancel: &CancelToken,
    keep_records: bool,
) -> Result<Vec<ValidatedCert>, PemFailure> {
    let ders = cert_ders_from_pem(pem, cancel)?;
    let mut certs = Vec::with_capacity(ders.len());
    for der in ders {
        if cancel.is_cancelled() {
            return Err(PemFailure::Cancelled);
        }
        if let Some(cert) = validated_cert(der, keep_records) {
            certs.push(cert);
        }
    }
    Ok(certs)
}

/// Decode one directory entry. Unlike the direct-file path, OTP's list
/// comprehension abandons the whole file when any certificate DER is invalid.
fn directory_certs_from_pem(
    pem: &[u8],
    cancel: &CancelToken,
    keep_records: bool,
) -> Result<Vec<ValidatedCert>, PemFailure> {
    let ders = cert_ders_from_pem(pem, cancel)?;
    let mut certs = Vec::with_capacity(ders.len());
    for der in ders {
        if cancel.is_cancelled() {
            return Err(PemFailure::Cancelled);
        }
        let Some(cert) = validated_cert(der, keep_records) else {
            return Err(PemFailure::Malformed);
        };
        certs.push(cert);
    }
    Ok(certs)
}

/// Try paths in order, carrying OTP's last concrete error forward.
fn load_paths<'a>(
    paths: impl IntoIterator<Item = &'a Path>,
    default_failure: LoadFailure,
    cancel: &CancelToken,
    keep_records: bool,
) -> WorkerResult<LoadedCerts> {
    let mut failure = default_failure;

    for path in paths {
        if cancel.is_cancelled() {
            return Err(WorkerFailure::Cancelled);
        }
        let read = if path.is_dir() {
            load_from_dir(path, cancel, keep_records)
        } else if path.is_file() {
            load_from_file(path, cancel, keep_records)
        } else {
            // `dir_or_file/1` preserves the current error for a missing path.
            continue;
        };

        match read {
            Ok(certs) => return Ok(certs),
            Err(WorkerFailure::Load(current)) => failure = current,
            Err(WorkerFailure::Cancelled) => return Err(WorkerFailure::Cancelled),
        }
    }

    Err(WorkerFailure::Load(failure))
}

/// Default-path load. OTP: `load/0` (Linux branch).
fn load_default(cancel: &CancelToken, keep_records: bool) -> WorkerResult<LoadedCerts> {
    // On a non-Linux host the trust-store layout differs; we only support the
    // Linux paths natively. OTP returns `{error, {enotsup, Os}}` for an
    // unsupported OS -- we mirror the *shape* with a generic enotsup tuple.
    if cfg!(target_os = "linux") {
        load_paths(
            LINUX_PATHS.iter().map(|path| Path::new(*path)),
            LoadFailure::NoCaCertsFound,
            cancel,
            keep_records,
        )
    } else {
        Err(WorkerFailure::Load(LoadFailure::UnsupportedOs))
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
pub fn bif_cacerts_get_0() -> Result<NativeOutcome, Exception> {
    let cache = dreamvm_resources::vm_settings::current_cacerts();
    let snapshot = match cache.as_ref() {
        Some(cache) => cache.snapshot(),
        None => dreamvm_resources::vm_settings::with_current_cacerts(CaCertsCache::snapshot),
    };

    let work = move |cancel: CancelToken| match snapshot {
        Some(ders) => decode_cached(&ders, &cancel).map(GetWork::Cached),
        None => load_default(&cancel, true).map(GetWork::Loaded),
    };

    if async_bif::owning_pid_attribution().is_some() {
        let token = CancelToken::new();
        let worker_token = token.clone();
        let closure_token = token.clone();
        let guard = CancelOnDrop::new(token);
        return dreamvm_bif_inet::trap_blocking_slot_with(
            move || work(closure_token),
            worker_token,
            guard,
            move |result| {
                finish_get(result, |ders| match cache {
                    Some(cache) => cache.replace(ders),
                    None => dreamvm_resources::vm_settings::with_current_cacerts(|cache| {
                        cache.replace(ders);
                    }),
                })
            },
            rust_panic_dead,
        );
    }

    let result = work(CancelToken::never());
    let term = finish_get(result, |ders| {
        dreamvm_resources::vm_settings::with_current_cacerts(|cache| cache.replace(ders));
    })?;
    Ok(NativeOutcome::Return(term))
}

/// `public_key:cacerts_load() -> ok | {error, Reason}`.
///
/// (Re)load from the platform default paths and refresh the cache.
/// OTP: `public_key:cacerts_load/0` -> `pubkey_os_cacerts:load/0`.
#[dreamvm_bif_macro::bif(module = "public_key", name = "cacerts_load", arity = 0, cost = 50)]
pub fn bif_cacerts_load_0() -> Result<NativeOutcome, Exception> {
    schedule_load(|cancel| load_default(cancel, false))
}

/// `public_key:cacerts_load(Path) -> ok | {error, Reason}`.
///
/// (Re)load from an explicit file or directory and refresh the cache. `Path`
/// is one `file:filename_all()` -- a charlist or binary. OTP's public wrapper
/// passes it as the sole entry to `pubkey_os_cacerts:load/1`.
#[dreamvm_bif_macro::bif(module = "public_key", name = "cacerts_load", arity = 1, cost = 50)]
pub fn bif_cacerts_load_1(path_term: Term) -> Result<NativeOutcome, Exception> {
    let path = match parse_one_path(&path_term) {
        Some(path) => path,
        None => return Err(Exception::error(Term::atom(atom_badarg()))),
    };
    schedule_load(move |cancel| {
        load_paths(
            std::iter::once(path.as_path()),
            LoadFailure::Enoent,
            cancel,
            false,
        )
    })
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

enum GetWork {
    Cached(Vec<OffHeapTerm>),
    Loaded(LoadedCerts),
}

fn schedule_load<Op>(op: Op) -> Result<NativeOutcome, Exception>
where
    Op: FnOnce(&CancelToken) -> WorkerResult<LoadedCerts> + Send + 'static,
{
    let cache = dreamvm_resources::vm_settings::current_cacerts();
    if async_bif::owning_pid_attribution().is_some() {
        let token = CancelToken::new();
        let worker_token = token.clone();
        let closure_token = token.clone();
        let guard = CancelOnDrop::new(token);
        return dreamvm_bif_inet::trap_blocking_slot_with(
            move || op(&closure_token),
            worker_token,
            guard,
            move |result| {
                finish_load(result, |ders| match cache {
                    Some(cache) => cache.replace(ders),
                    None => dreamvm_resources::vm_settings::with_current_cacerts(|cache| {
                        cache.replace(ders);
                    }),
                })
            },
            rust_panic_dead,
        );
    }

    let result = op(&CancelToken::never());
    let term = finish_load(result, |ders| {
        dreamvm_resources::vm_settings::with_current_cacerts(|cache| cache.replace(ders));
    })?;
    Ok(NativeOutcome::Return(term))
}

fn finish_load(
    result: WorkerResult<LoadedCerts>,
    replace: impl FnOnce(Vec<Vec<u8>>),
) -> Result<Term, Exception> {
    match result {
        Ok(loaded) => {
            let (ders, _records) = loaded.split();
            replace(ders);
            Ok(atom_ok())
        }
        Err(WorkerFailure::Load(reason)) => Ok(error_tuple(reason.term())),
        Err(WorkerFailure::Cancelled) => Err(rust_panic_exception()),
    }
}

fn finish_get(
    result: WorkerResult<GetWork>,
    replace: impl FnOnce(Vec<Vec<u8>>),
) -> Result<Term, Exception> {
    match result {
        Ok(GetWork::Cached(records)) => Ok(records_to_cert_list(records)),
        Ok(GetWork::Loaded(loaded)) => {
            let (ders, records) = loaded.split();
            let list = records_to_cert_list(records);
            replace(ders);
            Ok(list)
        }
        Err(WorkerFailure::Load(reason)) => {
            let value = Term::tuple(vec![atom("failed_load_cacerts"), reason.term()]);
            Err(Exception::error(value))
        }
        Err(WorkerFailure::Cancelled) => Err(rust_panic_exception()),
    }
}

fn decode_cached(ders: &[Vec<u8>], cancel: &CancelToken) -> WorkerResult<Vec<OffHeapTerm>> {
    let mut records = Vec::with_capacity(ders.len());
    for der in ders {
        if cancel.is_cancelled() {
            return Err(WorkerFailure::Cancelled);
        }
        if let Some(record) = combined_cert_from_der(der) {
            records.push(OffHeapTerm::detach(&record));
        }
    }
    Ok(records)
}

/// Copy detached worker output into the resumed process's current arena.
fn records_to_cert_list(records: Vec<OffHeapTerm>) -> Term {
    let mut arena = Arena::current();
    let records = records
        .into_iter()
        .map(|record| record.as_term().copy_into(&mut arena))
        .collect();
    t_list(records)
}

fn rust_panic_exception() -> Exception {
    Exception::error(atom("rust_panic"))
}

fn rust_panic_dead() -> Result<Term, Exception> {
    Err(rust_panic_exception())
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
