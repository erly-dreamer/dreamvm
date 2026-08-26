//! `public_key:cacerts_get/0`, `cacerts_load/0,1`, and `cacerts_clear/0`:
//! the OS trust-store surface that `ssl`'s `{cacerts, public_key:cacerts_get()}`
//! (and the OTP-25 `verify_peer` defaults) depend on.
//!
//! ## What this implements
//!
//! - `public_key:cacerts_get/0 -> [#cert{}]`: the OS CA bundle as a list of
//!   `combined_cert()` records (`{cert, Der, OtpCert}`). Loads lazily on first
//!   call and caches the raw DER bytes for the current VM. The record list is
//!   rebuilt for each call so cached state never retains a process-heap term.
//! - `public_key:cacerts_load/0 -> ok | {error, Reason}`: (re)load from the
//!   platform default paths and refresh the cache.
//! - `public_key:cacerts_load/1 -> ok | {error, Reason}`: (re)load from an
//!   explicit file or directory path.
//! - `public_key:cacerts_clear/0 -> boolean()`: drop the cache; `true` if a
//!   cache was present, `false` otherwise.
//!
//! ## OTP reference
//!
//! `pubkey_os_cacerts` (`get/0`, `load/0`, `load/1`, `clear/0`,
//! `decode_result/1`, `load_from_files/1`, `linux_paths/0`) and `public_key`
//! (`cacerts_get/0`, `cacerts_load/0,1`, `cacerts_clear/0`). Each `#cert{}` is
//! `{cert, Der, public_key:pkix_decode_cert(Der, otp)}`: the `der` field is
//! the raw DER binary and the `otp` field is the `'OTPCertificate'` record,
//! probed against OTP 29.0.5 (`tuple_size(Cert) == 3`, tag `cert`;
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
//! `{error, {enotsup, _}}` from `cacerts_load/0`; promote per consumer.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{Class, ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_resources::CancelToken;
#[cfg(test)]
use dreamvm_resources::async_bif;
use dreamvm_resources::cacerts_cache::CaCertsTransactionExhausted;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::cacerts_cache::{
    CaCertsExplicitReplaceIntent, CaCertsLazyFillIntent, CaCertsLookup,
};
use dreamvm_term::Term;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{BuiltTerm, RegionSetTermBuildRejection, TermBuilder};
use erly_symbols::Atom;
use rustls_pemfile::{Item, read_one_from_slice};

use crate::certificate_result::{CertificateResult, CombinedCertificateResult};
use crate::pki::{combined_certificate_result_from_der, otp_certificate_result_from_der, t_list};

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
    use dreamvm_error::Class;
    use dreamvm_term::ReprView;

    fn assert_system_limit(exception: Exception) {
        assert_eq!(exception.class, Class::Error);
        assert_eq!(exception.flags.reason_code_index(), 15);
        assert!(matches!(
            exception.value.view(),
            ReprView::Atom(atom) if atom.atom().as_str() == "system_limit"
        ));
    }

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
        let pid = dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 1, 0, 0));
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

    #[test]
    fn transaction_exhaustion_prevents_load_and_lazy_get_success() {
        let load_error = finish_load(Ok(LoadedCerts { certs: Vec::new() }), |_ders| {
            Err(cache_exhausted(CaCertsTransactionExhausted))
        })
        .unwrap_err();
        assert_system_limit(load_error);

        let get_error = finish_get(
            Ok(GetWork::Loaded(LoadedCerts { certs: Vec::new() })),
            |_ders| Err(cache_exhausted(CaCertsTransactionExhausted)),
        )
        .unwrap_err();
        assert_system_limit(get_error);
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn fixture_loaded_certificates() -> LoadedCerts {
        let certs = certs_from_pem(
            include_bytes!("../tests/fixtures/cacerts_bundle.pem"),
            &CancelToken::never(),
            true,
        )
        .expect("fixture PEM decodes");
        LoadedCerts { certs }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn selected_recipes_build_typed_certificate_and_failure_results() {
        let get = CacertsGetResumeRecipe {
            completion: SelectedGetCompletion {
                result: Ok(GetWork::Loaded(fixture_loaded_certificates())),
                publication: None,
            },
        };
        let (terminal, returns, raises) = crate::trap_resume::probe_recipe(get);
        assert_eq!(terminal, dreamvm_error::ResumeContextTerminal::Returned);
        assert_eq!((returns, raises), (1, 0));

        let get_error = CacertsGetResumeRecipe {
            completion: SelectedGetCompletion {
                result: Err(WorkerFailure::Load(LoadFailure::Enoent)),
                publication: None,
            },
        };
        let (terminal, returns, raises) = crate::trap_resume::probe_recipe(get_error);
        assert_eq!(terminal, dreamvm_error::ResumeContextTerminal::Raised);
        assert_eq!((returns, raises), (0, 1));

        let load_error = CacertsLoadResumeRecipe {
            completion: SelectedLoadCompletion {
                result: Err(WorkerFailure::Load(LoadFailure::NoCaCertsFound)),
                publication: None,
            },
        };
        let (terminal, returns, raises) = crate::trap_resume::probe_recipe(load_error);
        assert_eq!(terminal, dreamvm_error::ResumeContextTerminal::Returned);
        assert_eq!((returns, raises), (1, 0));
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    #[test]
    fn destination_rejection_does_not_publish_lazy_cache_fill() {
        struct RejectDestination;

        impl dreamvm_error::ResumeDestination for RejectDestination {
            fn install_return_term(
                &mut self,
                _plan: dreamvm_term::PreparedTermBuildPlan,
            ) -> Result<(), ResumeFailure> {
                Err(ResumeFailure::new(
                    dreamvm_error::ResumeFailureKind::Install,
                    false,
                ))
            }

            fn install_raise_term(
                &mut self,
                _class: Class,
                _plan: dreamvm_term::PreparedTermBuildPlan,
            ) -> Result<(), ResumeFailure> {
                unreachable!("success recipe returns")
            }

            fn install_raise_owned_exception(
                &mut self,
                _exception: dreamvm_error::OwnedException,
            ) -> Result<(), ResumeFailure> {
                unreachable!("success recipe returns")
            }
        }

        let cache = Arc::new(dreamvm_resources::cacerts_cache::CaCertsCache::default());
        let CaCertsLookup::LazyFill(publication) = cache.snapshot_or_lazy_fill().unwrap() else {
            panic!("empty cache reserves lazy publication")
        };
        let recipe = CacertsGetResumeRecipe {
            completion: SelectedGetCompletion {
                result: Ok(GetWork::Loaded(fixture_loaded_certificates())),
                publication: Some(publication),
            },
        };
        let mut destination = RejectDestination;
        let mut context = ResumeContext::new(&mut destination);
        assert!(Box::new(recipe).resume(&mut context).is_err());
        assert!(cache.snapshot().is_none());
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

    #[cfg(feature = "term-heap-kernel-migration")]
    fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Self::Enoent => builder.atom(Atom::known("enoent")),
            Self::NoCaCertsFound => builder.atom(Atom::known("no_cacerts_found")),
            Self::UnsupportedOs => {
                let enotsup = builder.atom(Atom::known("enotsup"))?;
                let os = builder.atom(Atom::known("os"))?;
                builder.tuple(&[enotsup, os])
            }
        }
    }
}

enum WorkerFailure {
    Load(LoadFailure),
    Cancelled,
}

struct ValidatedCert {
    der: Vec<u8>,
    certificate: Option<CertificateResult>,
}

struct LoadedCerts {
    certs: Vec<ValidatedCert>,
}

impl LoadedCerts {
    fn split(self) -> (Arc<[Vec<u8>]>, Vec<CombinedCertificateResult>) {
        let (ders, records) = self.certs.into_iter().fold(
            (Vec::new(), Vec::new()),
            |(mut ders, mut records), cert| {
                if let Some(certificate) = cert.certificate {
                    records.push(CombinedCertificateResult {
                        der: cert.der.clone(),
                        certificate,
                    });
                }
                ders.push(cert.der);
                (ders, records)
            },
        );
        (ders.into(), records)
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
    let certificate = otp_certificate_result_from_der(&der)?;
    Some(ValidatedCert {
        der,
        certificate: keep_record.then_some(certificate),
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
///
/// # Errors
///
/// Raises an `error`-class exception carrying `{failed_load_cacerts, Reason}`
/// when the platform trust store cannot be read, matching OTP. Raises
/// `error:badarg` when the dirty-worker pool is unavailable and
/// `error:system_limit` when the cache transaction counter is exhausted.
#[dreamvm_bif_macro::bif(module = "public_key", name = "cacerts_get", arity = 0, cost = 50)]
pub fn bif_cacerts_get_0() -> Result<NativeOutcome, Exception> {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        let cache = dreamvm_resources::vm_settings::current_or_standalone_cacerts();
        let snapshot = cache.snapshot();
        let work = move |cancel: CancelToken| match snapshot {
            Some(ders) => decode_cached(&ders, &cancel).map(GetWork::Cached),
            None => load_default(&cancel, true).map(GetWork::Loaded),
        };
        dreamvm_resources::native_trap::trap_blocking_with(
            work,
            move |result| {
                finish_get(result, |ders| {
                    cache.replace_prebuilt(ders).map_err(cache_exhausted)
                })
            },
            rust_panic_dead,
        )
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    {
        let cache = dreamvm_resources::vm_settings::current_or_standalone_cacerts();
        let request = match cache.snapshot_or_lazy_fill().map_err(cache_exhausted)? {
            CaCertsLookup::Cached(ders) => SelectedGetRequest::Cached(ders),
            CaCertsLookup::LazyFill(publication) => SelectedGetRequest::Lazy(publication),
        };
        dreamvm_resources::native_trap::trap_blocking_resume_with(
            move |cancel| match request {
                SelectedGetRequest::Cached(ders) => SelectedGetCompletion {
                    result: decode_cached(&ders, &cancel).map(GetWork::Cached),
                    publication: None,
                },
                SelectedGetRequest::Lazy(publication) => SelectedGetCompletion {
                    result: load_default(&cancel, true).map(GetWork::Loaded),
                    publication: Some(publication),
                },
            },
            finish_selected_get,
            |completion| Box::new(CacertsGetResumeRecipe { completion }),
            || Box::new(CacertsGetResumeRecipe::worker_dead()),
        )
    }
}

/// `public_key:cacerts_load() -> ok | {error, Reason}`.
///
/// (Re)load from the platform default paths and refresh the cache.
/// OTP: `public_key:cacerts_load/0` -> `pubkey_os_cacerts:load/0`.
///
/// # Errors
///
/// Raises `error:badarg` when the dirty-worker pool is unavailable and
/// `error:system_limit` when the cache transaction counter is exhausted. A
/// trust store that cannot be read is `{error, Reason}` in the return value,
/// not an exception. `cacerts_load` reports where `cacerts_get` raises.
#[dreamvm_bif_macro::bif(module = "public_key", name = "cacerts_load", arity = 0, cost = 50)]
pub fn bif_cacerts_load_0() -> Result<NativeOutcome, Exception> {
    schedule_load(|cancel| load_default(cancel, false))
}

/// `public_key:cacerts_load(Path) -> ok | {error, Reason}`.
///
/// (Re)load from an explicit file or directory and refresh the cache. `Path`
/// is one `file:filename_all()` -- a charlist or binary. OTP's public wrapper
/// passes it as the sole entry to `pubkey_os_cacerts:load/1`.
///
/// # Errors
///
/// Raises `error:badarg` when the dirty-worker pool is unavailable and
/// `error:system_limit` when the cache transaction counter is exhausted. A
/// trust store that cannot be read is `{error, Reason}` in the return value,
/// not an exception. `cacerts_load` reports where `cacerts_get` raises.
/// A `Path` that is neither a charlist nor a binary is `{error, Reason}` on the
/// same footing.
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
///
/// # Errors
///
/// Raises `error:system_limit` when the cache transaction counter is
/// exhausted. An absent cache is `false` in the return value, not an error.
#[dreamvm_bif_macro::bif(module = "public_key", name = "cacerts_clear", arity = 0, cost = 5)]
pub fn bif_cacerts_clear_0() -> Result<Term, Exception> {
    let had = dreamvm_resources::vm_settings::current_or_standalone_cacerts()
        .clear()
        .map_err(cache_exhausted)?;
    Ok(atom(if had { "true" } else { "false" }))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

enum GetWork {
    Cached(Vec<CombinedCertificateResult>),
    Loaded(LoadedCerts),
}

#[cfg(feature = "term-heap-kernel-migration")]
enum SelectedGetRequest {
    Cached(Arc<[Vec<u8>]>),
    Lazy(CaCertsLazyFillIntent),
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedGetCompletion {
    result: WorkerResult<GetWork>,
    publication: Option<CaCertsLazyFillIntent>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SelectedLoadCompletion {
    result: WorkerResult<LoadedCerts>,
    publication: Option<CaCertsExplicitReplaceIntent>,
}

#[cfg(feature = "term-heap-kernel-migration")]
struct CacertsGetResumeRecipe {
    completion: SelectedGetCompletion,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl CacertsGetResumeRecipe {
    fn worker_dead() -> Self {
        Self {
            completion: SelectedGetCompletion {
                result: Err(WorkerFailure::Cancelled),
                publication: None,
            },
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for CacertsGetResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let Self { completion } = *self;
        let SelectedGetCompletion {
            result,
            publication,
        } = completion;
        match result {
            Ok(GetWork::Cached(records)) => return_certificate_records(context, records),
            Ok(GetWork::Loaded(loaded)) => {
                let (ders, records) = loaded.split();
                let disposition = return_certificate_records(context, records)?;
                if let Some(publication) = publication {
                    publication.publish(ders);
                }
                Ok(disposition)
            }
            Err(WorkerFailure::Load(reason)) => {
                context.raise_term(Class::Error, move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let failed = builder.atom(Atom::known("failed_load_cacerts"))?;
                    let reason = reason.build(builder)?;
                    let tuple = builder.tuple(&[failed, reason])?;
                    builder.select_result(tuple)
                })
            }
            Err(WorkerFailure::Cancelled) => {
                crate::trap_resume::raise_atom(context, Atom::known("rust_panic"))
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct CacertsLoadResumeRecipe {
    completion: SelectedLoadCompletion,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl CacertsLoadResumeRecipe {
    fn worker_dead() -> Self {
        Self {
            completion: SelectedLoadCompletion {
                result: Err(WorkerFailure::Cancelled),
                publication: None,
            },
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for CacertsLoadResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let Self { completion } = *self;
        let SelectedLoadCompletion {
            result,
            publication,
        } = completion;
        match result {
            Ok(loaded) => {
                let (ders, _records) = loaded.split();
                let disposition = context.return_term(|builder, roots| {
                    debug_assert!(roots.is_empty());
                    let ok = builder.atom(Atom::known("ok"))?;
                    builder.select_result(ok)
                })?;
                if let Some(publication) = publication {
                    publication.publish(ders);
                }
                Ok(disposition)
            }
            Err(WorkerFailure::Load(reason)) => context.return_term(move |builder, roots| {
                debug_assert!(roots.is_empty());
                let error = builder.atom(Atom::known("error"))?;
                let reason = reason.build(builder)?;
                let tuple = builder.tuple(&[error, reason])?;
                builder.select_result(tuple)
            }),
            Err(WorkerFailure::Cancelled) => {
                crate::trap_resume::raise_atom(context, Atom::known("rust_panic"))
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn return_certificate_records(
    context: &mut ResumeContext<'_>,
    records: Vec<CombinedCertificateResult>,
) -> Result<ResumeDisposition, ResumeFailure> {
    context.return_term(move |builder, roots| {
        debug_assert!(roots.is_empty());
        let mut built = Vec::new();
        built
            .try_reserve_exact(records.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for record in records {
            built.push(record.build(builder)?);
        }
        let list = crate::trap_resume::binary_list(builder, &built)?;
        builder.select_result(list)
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn finish_selected_get(completion: SelectedGetCompletion) -> Result<Term, Exception> {
    let SelectedGetCompletion {
        result,
        publication,
    } = completion;
    finish_get(result, move |ders| {
        if let Some(publication) = publication {
            publication.publish(ders);
        }
        Ok(())
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn finish_selected_load(completion: SelectedLoadCompletion) -> Result<Term, Exception> {
    let SelectedLoadCompletion {
        result,
        publication,
    } = completion;
    finish_load(result, move |ders| {
        if let Some(publication) = publication {
            publication.publish(ders);
        }
        Ok(())
    })
}

fn schedule_load<Op>(op: Op) -> Result<NativeOutcome, Exception>
where
    Op: FnOnce(&CancelToken) -> WorkerResult<LoadedCerts> + Send + 'static,
{
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    {
        let cache = dreamvm_resources::vm_settings::current_or_standalone_cacerts();
        dreamvm_resources::native_trap::trap_blocking_with(
            move |cancel| op(&cancel),
            move |result| {
                finish_load(result, |ders| {
                    cache.replace_prebuilt(ders).map_err(cache_exhausted)
                })
            },
            rust_panic_dead,
        )
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    {
        let cache = dreamvm_resources::vm_settings::current_or_standalone_cacerts();
        let publication = cache.explicit_replace().map_err(cache_exhausted)?;
        dreamvm_resources::native_trap::trap_blocking_resume_with(
            move |cancel| SelectedLoadCompletion {
                result: op(&cancel),
                publication: Some(publication),
            },
            finish_selected_load,
            |completion| Box::new(CacertsLoadResumeRecipe { completion }),
            || Box::new(CacertsLoadResumeRecipe::worker_dead()),
        )
    }
}

fn finish_load(
    result: WorkerResult<LoadedCerts>,
    replace: impl FnOnce(Arc<[Vec<u8>]>) -> Result<(), Exception>,
) -> Result<Term, Exception> {
    match result {
        Ok(loaded) => {
            let (ders, _records) = loaded.split();
            replace(ders)?;
            Ok(atom_ok())
        }
        Err(WorkerFailure::Load(reason)) => Ok(error_tuple(reason.term())),
        Err(WorkerFailure::Cancelled) => Err(rust_panic_exception()),
    }
}

fn finish_get(
    result: WorkerResult<GetWork>,
    replace: impl FnOnce(Arc<[Vec<u8>]>) -> Result<(), Exception>,
) -> Result<Term, Exception> {
    match result {
        Ok(GetWork::Cached(records)) => Ok(records_to_cert_list(records)),
        Ok(GetWork::Loaded(loaded)) => {
            let (ders, records) = loaded.split();
            let list = records_to_cert_list(records);
            replace(ders)?;
            Ok(list)
        }
        Err(WorkerFailure::Load(reason)) => {
            let value = Term::tuple(vec![atom("failed_load_cacerts"), reason.term()]);
            Err(Exception::error(value))
        }
        Err(WorkerFailure::Cancelled) => Err(rust_panic_exception()),
    }
}

fn decode_cached(
    ders: &[Vec<u8>],
    cancel: &CancelToken,
) -> WorkerResult<Vec<CombinedCertificateResult>> {
    let mut records = Vec::with_capacity(ders.len());
    for der in ders {
        if cancel.is_cancelled() {
            return Err(WorkerFailure::Cancelled);
        }
        if let Some(record) = combined_certificate_result_from_der(der) {
            records.push(record);
        }
    }
    Ok(records)
}

fn records_to_cert_list(records: Vec<CombinedCertificateResult>) -> Term {
    t_list(records.into_iter().map(|record| record.to_term()).collect())
}

fn cache_exhausted(_error: CaCertsTransactionExhausted) -> Exception {
    Exception::system_limit_no_interner()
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
