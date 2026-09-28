// VM-owned TLS registry, verifier cache, and source-free resource lookups.
// Included in the TLS owner module so legacy and selected paths share
// the same private registry and exact resource identity.

/// Maximum number of TLS sessions retained by rustls for one VM.
const CLIENT_SESSION_CACHE_SIZE: usize = 256;

/// Maximum number of server names represented by the rustls session cache.
///
/// `ClientSessionMemoryCache` retains at most eight TLS 1.3 tickets per server,
/// so its 256-session default covers 32 server names. A verifier identity only
/// matters while a compatible resumable server entry can still exist.
const VERIFY_PEER_VERIFIER_CACHE_SIZE: usize = CLIENT_SESSION_CACHE_SIZE / 8;

/// Shorthand for a type-erased shared server-cert verifier `Arc`.
type SharedServerVerifier = Arc<dyn rustls::client::danger::ServerCertVerifier>;

#[derive(Debug)]
struct CachedServerVerifier {
    verifier: SharedServerVerifier,
    inserted_at: u64,
}

/// Bounded verifier identities used by rustls session resumption in one VM.
///
/// Hits take a shared read lock. New root sets build their webpki verifier
/// outside the write lock, then insert it with FIFO eviction. Evicting a
/// verifier can only make an otherwise eligible session perform a full
/// handshake; certificate verification still uses the newly built verifier.
#[derive(Debug, Default)]
struct VerifyPeerVerifierCache {
    entries: HashMap<Vec<u8>, CachedServerVerifier>,
    next_insertion: u64,
}

impl VerifyPeerVerifierCache {
    fn get(&self, key: &[u8]) -> Option<SharedServerVerifier> {
        self.entries
            .get(key)
            .map(|entry| Arc::clone(&entry.verifier))
    }

    fn insert(&mut self, key: Vec<u8>, verifier: SharedServerVerifier) -> SharedServerVerifier {
        if let Some(existing) = self.entries.get(&key) {
            return Arc::clone(&existing.verifier);
        }

        if self.entries.len() >= VERIFY_PEER_VERIFIER_CACHE_SIZE {
            let oldest = self
                .entries
                .values()
                .map(|entry| entry.inserted_at)
                .min()
                .expect("a full verifier cache has an oldest entry");
            self.entries.retain(|_, entry| entry.inserted_at != oldest);
        }

        let inserted_at = self.next_insertion;
        self.next_insertion = self.next_insertion.wrapping_add(1);
        self.entries.insert(
            key,
            CachedServerVerifier {
                verifier: Arc::clone(&verifier),
                inserted_at,
            },
        );
        verifier
    }
}

/// Client session store for TLS session resumption within one VM.
///
/// rustls's resumption is keyed off a `ClientSessionStore` carried by the
/// `ClientConfig`. DREAM rebuilds a fresh `ClientConfig` on every
/// `ssl:connect/3,4` call, so a per-config store (rustls's default) is
/// created and dropped each call -- a second connect could never reuse the
/// first connect's ticket/session. Sharing one store across every
/// `ssl:connect` in the same VM makes resumption observable: the ticket a server
/// issues on the first connection is found and offered on the second.
///
/// This mirrors OTP's per-VM session cache (`ssl_session_cache`), which is a
/// single VM-wide table the client consults across `ssl:connect` calls.
/// The store is keyed internally by server name, so connections to different
/// hosts do not cross-contaminate. 256 entries matches rustls's own default
/// (`Resumption::in_memory_sessions`).
///
/// OTP: `ssl_manager` / `ssl_session_cache` (`lib/ssl/src/ssl_session.erl`);
/// `{reuse_sessions, true}` and `{session_tickets, auto}` consult this cache.
/// A `ClientSessionStore` wrapper implementing OTP's `{session_tickets, manual}`
/// *receive-but-never-auto-resume* policy.
///
/// In OTP, `manual` mode differs from `auto` in one observable way: the client
/// does **not** transparently reuse received tickets on a later connect. The
/// user is meant to capture the ticket out of band (OTP delivers it as
/// `{ssl, session_ticket, Ticket}`) and opt in to resumption per-connect via
/// `{use_ticket, [Ticket]}`. Empirically (OTP 29.0.5 loopback): a second
/// `manual` connect *without* `use_ticket` reports
/// `{session_resumption, false}` -- i.e. tickets received under `manual` are
/// never silently offered.
///
/// rustls has no built-in "store but don't take" mode: the `Resumption::store`
/// policy always consults `take_tls13_ticket` on the next connect. We model
/// `manual` by wrapping the shared cache so:
///
/// - `insert_tls13_ticket` delegates to the inner cache (the ticket is received
///   and recorded -- the observable receipt event), and
/// - `take_tls13_ticket` returns `None` unconditionally, so the per-connect
///   handshake never auto-offers a stored TLS 1.3 PSK.
///
/// All other methods delegate to the inner cache. TLS 1.2 session reuse is
/// orthogonal (`{reuse_sessions, _}`) and left to the inner cache: `manual` is
/// a TLS 1.3-only `session_tickets` mode in OTP.
///
/// ## Scoped out (rustls limitation)
///
/// The OTP `{ssl, session_ticket, Ticket}` mailbox message and the functional
/// `{use_ticket, [Ticket]}` resume are *not* implemented. OTP's `Ticket` is a
/// map carrying the opaque `ticket` bytes, the derived `psk` (resumption
/// secret), and `cipher_suite`; `{use_ticket, _}` consumes those to reconstruct
/// a PSK offer. rustls 0.23's `Tls13ClientSessionValue` exposes **neither** the
/// opaque ticket (`ticket()` is `pub(crate)`) nor the PSK (`secret()` is
/// `pub(crate)`) nor a constructor (`new()` is `pub(crate)`), and offers no
/// serialization API. The resumption secret is therefore structurally
/// unreachable: a ticket cannot be exported to the user, nor reconstructed from
/// user-supplied bytes to drive `{use_ticket, _}`.
///
/// OTP: `client_option_tls13()` `{session_tickets, manual}`
/// (`lib/ssl/src/ssl.erl:1631`); manual no-auto-resume (`tls_client_ticket_store`).
#[derive(Debug)]
struct ManualTicketStore {
    inner: Arc<dyn rustls::client::ClientSessionStore>,
}

impl rustls::client::ClientSessionStore for ManualTicketStore {
    fn set_kx_hint(
        &self,
        server_name: rustls::pki_types::ServerName<'static>,
        group: rustls::NamedGroup,
    ) {
        self.inner.set_kx_hint(server_name, group);
    }

    fn kx_hint(
        &self,
        server_name: &rustls::pki_types::ServerName<'_>,
    ) -> Option<rustls::NamedGroup> {
        self.inner.kx_hint(server_name)
    }

    fn set_tls12_session(
        &self,
        server_name: rustls::pki_types::ServerName<'static>,
        value: rustls::client::Tls12ClientSessionValue,
    ) {
        self.inner.set_tls12_session(server_name, value);
    }

    fn tls12_session(
        &self,
        server_name: &rustls::pki_types::ServerName<'_>,
    ) -> Option<rustls::client::Tls12ClientSessionValue> {
        self.inner.tls12_session(server_name)
    }

    fn remove_tls12_session(&self, server_name: &rustls::pki_types::ServerName<'static>) {
        self.inner.remove_tls12_session(server_name);
    }

    fn insert_tls13_ticket(
        &self,
        server_name: rustls::pki_types::ServerName<'static>,
        value: rustls::client::Tls13ClientSessionValue,
    ) {
        // Receive the ticket (delegate to the inner cache) -- the observable
        // receipt event. It is stored but, per OTP `manual`, never auto-taken.
        self.inner.insert_tls13_ticket(server_name, value);
    }

    fn take_tls13_ticket(
        &self,
        _server_name: &rustls::pki_types::ServerName<'static>,
    ) -> Option<rustls::client::Tls13ClientSessionValue> {
        // OTP `manual`: never silently offer a stored ticket. The user must opt
        // in per-connect via `{use_ticket, _}` (scoped out -- see the type doc).
        None
    }
}

/// Live TLS resources and bounded client-resumption state owned by one VM.
///
/// rustls ties stored sessions to weak verifier identities. The registry keeps
/// a bounded, VM-local verifier cache beside the bounded session store so a
/// later connection can resume safely. Cache eviction falls back to a full
/// verified handshake.
pub struct TlsRegistry {
    listeners: StdMutex<HashMap<usize, Resource<TlsListenerState>>>,
    sockets: StdMutex<HashMap<usize, Resource<TlsSocketState>>>,
    client_session_store: Arc<dyn rustls::client::ClientSessionStore>,
    manual_ticket_store: Arc<dyn rustls::client::ClientSessionStore>,
    verify_peer_verifiers: StdRwLock<VerifyPeerVerifierCache>,
}

impl TlsRegistry {
    /// Create an empty registry and fresh session cache for one VM.
    #[must_use]
    pub fn new() -> Self {
        let client_session_store: Arc<dyn rustls::client::ClientSessionStore> = Arc::new(
            rustls::client::ClientSessionMemoryCache::new(CLIENT_SESSION_CACHE_SIZE),
        );
        let manual_ticket_store: Arc<dyn rustls::client::ClientSessionStore> =
            Arc::new(ManualTicketStore {
                inner: Arc::clone(&client_session_store),
            });
        Self {
            listeners: StdMutex::new(HashMap::new()),
            sockets: StdMutex::new(HashMap::new()),
            client_session_store,
            manual_ticket_store,
            verify_peer_verifiers: StdRwLock::new(VerifyPeerVerifierCache::default()),
        }
    }

    /// Whether this VM retains any TLS listener or socket owned by `owner`.
    #[doc(hidden)]
    #[must_use]
    pub fn has_resources_owned_by(&self, owner: &dreamvm_term::Pid) -> bool {
        self.listeners
            .lock()
            .expect("TLS listener registry poisoned")
            .values()
            .any(|resource| {
                resource
                    .with_value(|listener| listener.owner().as_ref() == Some(owner))
                    .unwrap_or(false)
            })
            || self
                .sockets
                .lock()
                .expect("TLS socket registry poisoned")
                .values()
                .any(|resource| {
                    resource
                        .with_value(|socket| socket.owner().as_ref() == Some(owner))
                        .unwrap_or(false)
                })
    }

    #[cfg(test)]
    fn register_listener(
        &self,
        res: Resource<TlsListenerState>,
    ) -> (usize, dreamvm_term::ResourceRef) {
        let rref = res.as_resource_ref();
        let key = rref.as_ptr() as usize;
        self.listeners
            .lock()
            .expect("tls listener registry poisoned")
            .insert(key, res);
        (key, rref)
    }

    fn register_socket(&self, res: Resource<TlsSocketState>) -> (usize, dreamvm_term::ResourceRef) {
        let rref = res.as_resource_ref();
        let key = rref.as_ptr() as usize;
        self.sockets
            .lock()
            .expect("tls socket registry poisoned")
            .insert(key, res);
        (key, rref)
    }

    fn listener(&self, key: usize) -> Option<Resource<TlsListenerState>> {
        self.listeners
            .lock()
            .expect("tls listener registry poisoned")
            .get(&key)
            .cloned()
    }

    fn socket(&self, key: usize) -> Option<Resource<TlsSocketState>> {
        self.sockets
            .lock()
            .expect("tls socket registry poisoned")
            .get(&key)
            .cloned()
    }

    fn remove_listener(&self, key: usize) -> Option<Resource<TlsListenerState>> {
        self.listeners
            .lock()
            .expect("tls listener registry poisoned")
            .remove(&key)
    }

    fn remove_socket(&self, key: usize) -> Option<Resource<TlsSocketState>> {
        self.sockets
            .lock()
            .expect("tls socket registry poisoned")
            .remove(&key)
    }

    fn client_session_store(&self) -> Arc<dyn rustls::client::ClientSessionStore> {
        Arc::clone(&self.client_session_store)
    }

    fn manual_ticket_store(&self) -> Arc<dyn rustls::client::ClientSessionStore> {
        Arc::clone(&self.manual_ticket_store)
    }

    /// Return the VM-owned verifier identity required for rustls resumption.
    ///
    /// The potentially expensive webpki construction stays outside the cache's
    /// write lock. If another scheduler inserts the same key first, its
    /// identity wins and this call drops the duplicate.
    fn shared_verify_peer(
        &self,
        root_store: &rustls::RootCertStore,
        mut key: Vec<u8>,
        depth: usize,
    ) -> Option<SharedServerVerifier> {
        if root_store.is_empty() {
            return None;
        }
        key.extend_from_slice(&(depth as u64).to_le_bytes());
        if let Some(verifier) = self.verify_peer_verifiers.read().ok()?.get(key.as_slice()) {
            return Some(verifier);
        }

        let webpki = rustls::client::WebPkiServerVerifier::builder(Arc::new(root_store.clone()))
            .build()
            .ok()?;
        let verifier = depth_limited(webpki, depth);
        Some(
            self.verify_peer_verifiers
                .write()
                .ok()?
                .insert(key, verifier),
        )
    }
}

impl Default for TlsRegistry {
    fn default() -> Self {
        Self::new()
    }
}

thread_local! {
    static CURRENT_TLS_REGISTRY: RefCell<Option<Arc<TlsRegistry>>> = const { RefCell::new(None) };
    static STANDALONE_TLS_REGISTRY: Arc<TlsRegistry> = Arc::new(TlsRegistry::new());
}

/// Install this VM's TLS registry on the current scheduler thread.
pub fn set_current_tls_registry(registry: Arc<TlsRegistry>) {
    CURRENT_TLS_REGISTRY.with(|current| *current.borrow_mut() = Some(registry));
}

/// Clear the scheduler thread's current TLS registry.
pub fn clear_current_tls_registry() {
    CURRENT_TLS_REGISTRY.with(|current| *current.borrow_mut() = None);
}

fn current_or_standalone_tls_registry() -> Arc<TlsRegistry> {
    CURRENT_TLS_REGISTRY.with(|current| {
        current
            .borrow()
            .clone()
            .unwrap_or_else(|| STANDALONE_TLS_REGISTRY.with(Arc::clone))
    })
}

/// A `ServerCertVerifier` that accepts any server certificate.
///
/// Backs the client-side `{verify, verify_none}` option (dev/test). Lifted to
/// module scope (rather than a per-call local type) so the resumption path can
/// hand out a *single shared `Arc`* across `ssl:connect` calls: rustls binds a
/// stored TLS session to the verifier `Arc` it was created with
/// (`persist::compatible_config` uses `Weak::ptr_eq`), so a fresh verifier per
/// connect would defeat resumption.
#[derive(Debug)]
struct VerifyNone;

impl rustls::client::danger::ServerCertVerifier for VerifyNone {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// A `ServerCertVerifier` that enforces OTP's `{depth, N}` path-length limit
/// before delegating to an inner verifier (a `WebPkiServerVerifier`).
///
/// rustls's webpki verifier has no path-length knob, so DREAM counts the
/// intermediates rustls presents in `verify_server_cert`. OTP's `depth` is "the
/// maximum number of non-self-issued intermediate certificates that can follow
/// the peer certificate" -- exactly the length of rustls's `intermediates`
/// slice (the certs between the end-entity and the trust anchor). A chain with
/// more intermediates than `depth` is rejected with a `rustls::Error::General`,
/// which DREAM maps to OTP's `handshake_failure` alert (OTP surfaces this as
/// `{tls_alert, {handshake_failure, "... {bad_cert, max_path_length_reached}"}}`).
///
/// The signature-verification delegations pass straight through to the inner
/// verifier -- depth only constrains the chain, not the signatures.
#[derive(Debug)]
struct DepthLimitedVerifier {
    inner: SharedServerVerifier,
    depth: usize,
}

impl rustls::client::danger::ServerCertVerifier for DepthLimitedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        if intermediates.len() > self.depth {
            return Err(rustls::Error::General(format!(
                "max_path_length_reached: chain has {} intermediate certificate(s), \
                 exceeds {{depth, {}}}",
                intermediates.len(),
                self.depth
            )));
        }
        self.inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// Wrap a server-cert verifier so OTP's `{depth, N}` path-length limit is
/// enforced. The cache and the inverse TLS connector share this helper.
fn depth_limited(inner: SharedServerVerifier, depth: usize) -> SharedServerVerifier {
    Arc::new(DepthLimitedVerifier { inner, depth })
}

/// A `ServerCertVerifier` that enforces OTP's OCSP-stapling requirement: when
/// the client configured `{stapling, staple}` (or a map), the server MUST return
/// a stapled OCSP response.  OTP hard-fails certificate validation with
/// `{bad_cert, missing_ocsp_staple}` when the staple is missing -- there is no
/// fallback to a direct OCSP query or CRL check -- and surfaces it as a
/// `bad_certificate` alert (`ssl_certificate:cert_status_check/5` returning
/// `{bad_cert, missing_ocsp_staple}` -> `ssl_handshake.erl` `?BAD_CERTIFICATE`).
///
/// rustls always emits the `status_request` extension in the ClientHello
/// (`CertificateStatusRequest::build_ocsp()`) and passes the server's stapled
/// response -- possibly empty -- to `verify_server_cert`'s `ocsp_response`
/// argument (TLS 1.2 and TLS 1.3).  The default WebPki verifier ignores those
/// bytes, so without this wrapper a DREAM stapling client SUCCEEDS against a
/// non-stapling server where OTP FAILS -- a silent BEAM divergence.  This
/// wrapper rejects an empty `ocsp_response` before delegating chain/host
/// validation to the inner verifier.
///
/// **Presence AND content enforcement.**  A missing staple is rejected as
/// `bad_certificate` (above).  A *present* staple is fully validated by
/// `dreamvm_bif_crypto::ocsp::validate_staple` -- a Rust mirror of OTP's
/// `public_key:pkix_ocsp_validate/5` (parse `OCSPResponse`/`BasicOCSPResponse`,
/// establish responder trust, verify the responder signature over
/// `tbsResponseData`, check `producedAt`/`thisUpdate`/`nextUpdate` freshness and
/// the optional nonce, then read `certStatus`).  The verdict maps onto OTP's
/// observable path-validation alert:
///
/// - `good`  -> accept (delegate the chain/host check to the inner verifier).
/// - `revoked` -> `CertificateError::Revoked` -> `certificate_revoked` alert,
///   matching OTP's `{bad_cert, {revoked, _}}` -> `?CERTIFICATE_REVOKED`.
/// - `undetermined` (unknown status, bad responder signature, stale, nonce
///   mismatch, no matching response, malformed) -> `CertificateError::BadEncoding`
///   -> `bad_certificate` alert, matching OTP's
///   `{bad_cert, {revocation_status_undetermined, _}}` -> `?BAD_CERTIFICATE`.
///
/// `roots` carries the configured trust anchors so the issuer certificate can be
/// resolved when the leaf is signed directly by a root (empty `intermediates`);
/// in the common case the issuer is `intermediates[0]`.
#[derive(Debug)]
struct StaplingVerifier {
    inner: SharedServerVerifier,
    roots: Arc<Vec<rustls::pki_types::CertificateDer<'static>>>,
}

impl rustls::client::danger::ServerCertVerifier for StaplingVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        if ocsp_response.is_empty() {
            // OTP: `{bad_cert, missing_ocsp_staple}` -> `?BAD_CERTIFICATE` alert.
            // `CertificateError::BadEncoding` is the rustls variant whose
            // `AlertDescription` mapping is `BadCertificate`, so DREAM sends the
            // same `bad_certificate` alert atom -- the load-bearing part of
            // `{tls_alert, {bad_certificate, _}}` (the description STRING is
            // DREAM's own, as with the other cert faults).  The variant is chosen
            // for its alert-atom mapping, not its literal "encoding" meaning.
            return Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::BadEncoding,
            ));
        }
        // Validate the chain/host FIRST (OTP does path validation before the
        // cert-status extension), so a broken chain surfaces its own alert and a
        // valid chain is the precondition for reading the OCSP verdict.
        let verified = self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;

        // The issuer of the end-entity: the first presented intermediate, or --
        // when the leaf is signed directly by a trust anchor -- the matching root.
        let issuer_der: &[u8] = match intermediates.first() {
            Some(issuer) => issuer.as_ref(),
            None => match resolve_issuer_from_roots(end_entity.as_ref(), &self.roots) {
                Some(der) => der,
                // Chain verified but no issuer recoverable: cannot validate the
                // staple content -> undetermined -> bad_certificate (never a
                // silent accept of an unvalidated staple).
                None => {
                    return Err(rustls::Error::InvalidCertificate(
                        rustls::CertificateError::BadEncoding,
                    ));
                }
            },
        };

        // OCSP nonce: `None` (no requested nonce). rustls' client CANNOT carry
        // one -- `CertificateStatusRequest::build_ocsp()` (rustls 0.23,
        // `msgs/handshake.rs`) hardcodes empty `responder_ids` + empty request
        // `extensions`, and both that type and `OcspCertificateStatusRequest`
        // are `pub(crate)`: there is no public API to inject the RFC 8954
        // OCSP-nonce request extension into the ClientHello `status_request`.
        //
        // This matches OTP's DEFAULT exactly. `?DEFAULT_OCSP_NONCE_OPT = false`
        // (`ssl_internal.hrl`), so `{stapling, staple}` / `#{}` send NO nonce
        // (`tls_handshake:ocsp_nonce/1 -> undefined`). With none sent, OTP's
        // `pubkey_ocsp:verify_nonce/2` takes the `{undefined, _} -> {ok, _}`
        // arm -- accept regardless of any response nonce -- which is precisely
        // what `None` does here (the `(None, _)` arm of `validate_staple`'s
        // nonce match). The one OTP path DREAM cannot reproduce is the explicit
        // `{stapling, #{ocsp_nonce => true}}` opt-in (a fresh nonce +
        // `nonce_mismatch` REJECT of a replayed response); it is unreachable via
        // rustls. The nonce-COMPARISON itself is complete + tested
        // (`dreamvm-bif-crypto/tests/ocsp_validate.rs`); only the SEND leg is
        // missing. See the OCSP nonce residual in the crate scope doc.
        map_ocsp_verdict(dreamvm_bif_crypto::ocsp::validate_staple(
            ocsp_response,
            issuer_der,
            end_entity.as_ref(),
            now.as_secs(),
            None,
        ))?;
        Ok(verified)
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// Map an OCSP staple verdict to the rustls certificate error whose alert atom
/// matches OTP's `ssl_handshake:path_validation_alert/3`:
///
/// - `Good` -> `Ok(())` (accept).
/// - `Revoked` -> `CertificateError::Revoked` -> `certificate_revoked`
///   (OTP `{bad_cert, {revoked, _}}` -> `?CERTIFICATE_REVOKED`).
/// - `Undetermined` -> `CertificateError::BadEncoding` -> `bad_certificate`
///   (OTP `{bad_cert, {revocation_status_undetermined, _}}` -> `?BAD_CERTIFICATE`).
fn map_ocsp_verdict(outcome: dreamvm_bif_crypto::ocsp::OcspOutcome) -> Result<(), rustls::Error> {
    use dreamvm_bif_crypto::ocsp::OcspVerdict;
    match outcome.verdict {
        OcspVerdict::Good => Ok(()),
        OcspVerdict::Revoked => Err(rustls::Error::InvalidCertificate(
            rustls::CertificateError::Revoked,
        )),
        OcspVerdict::Undetermined => Err(rustls::Error::InvalidCertificate(
            rustls::CertificateError::BadEncoding,
        )),
    }
}

/// Resolve the issuer certificate DER for `end_entity` from the configured trust
/// anchors, used when the leaf is signed directly by a root (rustls presents no
/// intermediate).  Matches the first root whose subject DN equals the leaf's
/// issuer DN.  Returns `None` if no root matches (or the leaf is unparseable).
fn resolve_issuer_from_roots<'a>(
    end_entity: &[u8],
    roots: &'a [rustls::pki_types::CertificateDer<'static>],
) -> Option<&'a [u8]> {
    roots
        .iter()
        .map(|root| root.as_ref())
        .find(|der| dreamvm_bif_crypto::ocsp::cert_is_issuer_of(der, end_entity))
}

/// Process-global shared `VerifyNone` for the resumption path. See `VerifyNone`.
static SHARED_VERIFY_NONE: OnceLock<SharedServerVerifier> = OnceLock::new();

fn shared_verify_none() -> SharedServerVerifier {
    SHARED_VERIFY_NONE
        .get_or_init(|| Arc::new(VerifyNone))
        .clone()
}

/// Process-global shared no-client-auth resolver for the resumption path.
///
/// rustls's `with_no_client_auth()` allocates a *fresh* `FailResolveClientCert`
/// `Arc` each call; `persist::compatible_config` rejects resumption when the
/// `ResolvesClientCert` `Arc` differs between the storing and resuming connect.
/// Sharing one instance keeps the no-client-cert resumption path compatible.
static SHARED_NO_CLIENT_AUTH: OnceLock<Arc<dyn rustls::client::ResolvesClientCert>> =
    OnceLock::new();

fn shared_no_client_auth() -> Arc<dyn rustls::client::ResolvesClientCert> {
    SHARED_NO_CLIENT_AUTH
        .get_or_init(|| {
            // A client config with no client cert; reuse its resolver. The
            // simplest stable source of the `FailResolveClientCert` resolver is
            // to construct one config and steal its resolver Arc.
            let cfg = rustls::ClientConfig::builder()
                .dangerous()
                .with_custom_certificate_verifier(shared_verify_none())
                .with_no_client_auth();
            cfg.client_auth_cert_resolver.clone()
        })
        .clone()
}

/// A `ServerCertVerifier` that runs OTP's `{verify_fun, {F, InitState}}` per
/// presented certificate on the VM (CLIENT side -- verifying the SERVER's
/// chain).
///
/// The wrapped `inner` verifier still performs the real chain/host/signature
/// checks; its overall verdict becomes the OTP event sequence: `Ok` fires
/// `valid`/`valid_peer`, a certificate error becomes `{bad_cert, Reason}` the
/// fun may override. The signature-verification hooks pass straight through to
/// `inner`. See `crate::verify_fun`.
#[derive(Debug)]
struct VerifyFunServerVerifier {
    inner: SharedServerVerifier,
    driver: Arc<crate::verify_fun::VerifyFunDriver>,
}

impl rustls::client::danger::ServerCertVerifier for VerifyFunServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let inner_verdict = match self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        ) {
            Ok(_) => Ok(()),
            // Only a CERTIFICATE error becomes a `{bad_cert, _}` event the fun
            // can override; a non-certificate (protocol / decode) error is a
            // hard failure rustls surfaces regardless, so pass it through.
            Err(e @ rustls::Error::InvalidCertificate(_)) => {
                Err(crate::verify_fun::bad_cert_reason(&e))
            }
            Err(e) => return Err(e),
        };
        let intermediate_ders: Vec<&[u8]> = intermediates.iter().map(|c| c.as_ref()).collect();
        match self
            .driver
            .run(end_entity.as_ref(), &intermediate_ders, inner_verdict)
        {
            Ok(()) => Ok(rustls::client::danger::ServerCertVerified::assertion()),
            Err(rej) => {
                tracing::debug!(target: "dreamvm_bif_ssl::verify_fun", reject = %rej, "verify_fun rejected the server certificate");
                Err(rej.to_rustls_error())
            }
        }
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// A `ClientCertVerifier` that runs OTP's `{verify_fun, {F, InitState}}` per
/// presented client certificate on the VM (SERVER side -- verifying the
/// CLIENT's chain under mutual TLS).
///
/// Mirror of [`VerifyFunServerVerifier`]; wraps the resolved
/// `WebPkiClientVerifier` (`verify_peer` + roots) and defers the auth-policy
/// hooks (`root_hint_subjects` / `offer_client_auth` / `client_auth_mandatory`)
/// to it so the server still requests a client certificate.
#[derive(Debug)]
struct VerifyFunClientVerifier {
    inner: Arc<dyn rustls::server::danger::ClientCertVerifier>,
    driver: Arc<crate::verify_fun::VerifyFunDriver>,
}

impl rustls::server::danger::ClientCertVerifier for VerifyFunClientVerifier {
    fn root_hint_subjects(&self) -> &[rustls::DistinguishedName] {
        self.inner.root_hint_subjects()
    }
    fn offer_client_auth(&self) -> bool {
        self.inner.offer_client_auth()
    }
    fn client_auth_mandatory(&self) -> bool {
        self.inner.client_auth_mandatory()
    }
    fn verify_client_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::server::danger::ClientCertVerified, rustls::Error> {
        let inner_verdict = match self
            .inner
            .verify_client_cert(end_entity, intermediates, now)
        {
            Ok(_) => Ok(()),
            Err(e @ rustls::Error::InvalidCertificate(_)) => {
                Err(crate::verify_fun::bad_cert_reason(&e))
            }
            Err(e) => return Err(e),
        };
        let intermediate_ders: Vec<&[u8]> = intermediates.iter().map(|c| c.as_ref()).collect();
        match self
            .driver
            .run(end_entity.as_ref(), &intermediate_ders, inner_verdict)
        {
            Ok(()) => Ok(rustls::server::danger::ClientCertVerified::assertion()),
            Err(rej) => {
                tracing::debug!(target: "dreamvm_bif_ssl::verify_fun", reject = %rej, "verify_fun rejected the client certificate");
                Err(rej.to_rustls_error())
            }
        }
    }
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// Wrap a server-cert verifier in [`VerifyFunServerVerifier`] when a
/// `{verify_fun, _}` driver is present; otherwise return `inner` unchanged.
fn wrap_verify_fun_server(
    inner: SharedServerVerifier,
    driver: &Option<Arc<crate::verify_fun::VerifyFunDriver>>,
) -> SharedServerVerifier {
    match driver {
        Some(driver) => Arc::new(VerifyFunServerVerifier {
            inner,
            driver: Arc::clone(driver),
        }),
        None => inner,
    }
}

/// Build the cache key for a root set: each anchor's DER bytes, sorted so the
/// key is order-independent, length-prefixed to avoid ambiguous concatenation.
fn root_set_key(ders: &[Vec<u8>]) -> Vec<u8> {
    let mut sorted: Vec<&Vec<u8>> = ders.iter().collect();
    sorted.sort();
    let mut key = Vec::new();
    for der in sorted {
        key.extend_from_slice(&(der.len() as u32).to_le_bytes());
        key.extend_from_slice(der);
    }
    key
}

#[cfg(test)]
fn register_tls_listener(res: Resource<TlsListenerState>) -> (usize, dreamvm_term::ResourceRef) {
    current_or_standalone_tls_registry().register_listener(res)
}

fn register_tls_socket(
    registry: &TlsRegistry,
    res: Resource<TlsSocketState>,
) -> (usize, dreamvm_term::ResourceRef) {
    registry.register_socket(res)
}

pub(crate) fn lookup_tls_listener(
    rref: &dreamvm_term::ResourceRef,
) -> Option<Resource<TlsListenerState>> {
    let key = rref.as_ptr() as usize;
    current_or_standalone_tls_registry().listener(key)
}

/// Look up a *connected* TLS socket by `rref`. A socket still paused in a staged
/// handshake (post-`transport_accept`, pre-`handshake`) is deliberately NOT
/// returned here, so every connected-socket BIF (recv/send/getopts/close/...)
/// treats it as "not a connected socket" -- its OTP-appropriate error path --
/// and the connected-only `TlsSocketState` accessors never see a paused socket.
/// The staged-handshake BIFs use [`lookup_tls_socket_any`].
pub(crate) fn lookup_tls_socket(
    rref: &dreamvm_term::ResourceRef,
) -> Option<Resource<TlsSocketState>> {
    lookup_tls_socket_any(rref)
        .filter(|res| res.with_value(|ss| ss.is_connected()).unwrap_or(false))
}

/// Look up a TLS socket by `rref` regardless of lifecycle (handshaking or
/// connected). Only the staged-handshake BIFs (`handshake/*`,
/// `handshake_continue/*`, `handshake_cancel/1`) need the paused arm.
pub(crate) fn lookup_tls_socket_any(
    rref: &dreamvm_term::ResourceRef,
) -> Option<Resource<TlsSocketState>> {
    let key = rref.as_ptr() as usize;
    current_or_standalone_tls_registry().socket(key)
}
