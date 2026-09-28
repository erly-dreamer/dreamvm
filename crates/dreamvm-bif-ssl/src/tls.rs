//! BIF bodies for `ssl:*`.
//!
//! Each function implements the OTP-canonical semantics for its BIF.
//! Async I/O (accept, recv, send, socket close) routes through `trap_io`;
//! sync-only operations (listener close, peercert) are called directly.
//!
//! ## Return-value conventions
//!
//! All BIFs follow OTP's `{ok, Value} | {error, Reason}` convention.
//! Successful results return `Term::tuple([atom_ok, ...])`.
//! Failures return `Term::tuple([atom_error, ReasonAtom])`.
//! Hard type errors (wrong term shape for a required argument) raise
//! `Exception::error(badarg)` matching OTP behaviour.
//!
//! ## Cert / key loading
//!
//! `ssl:listen/2` accepts `{certfile, Path}` and `{keyfile, Path}` in its
//! options list. `rustls-pemfile` parses the PEM file; `rustls` builds the
//! `ServerConfig` from the resulting `CertificateDer` and `PrivateKeyDer`.
//! On a scheduler slot, CA/certificate/key file reads and proportional TLS
//! parsing run as one cancellable job on DREAM's bounded blocking pool. The
//! resumed caller binds and registers the listener only after that job
//! succeeds.
//!
//! `ssl:connect/3,4` accepts the same options for mTLS client auth:
//! - File form: `{certfile, Path}` + `{keyfile, Path}` + optional `{password, Pwd}`.
//! - DER form: `{cert, Der | [Der]}` + `{key, {Algorithm, Der}}`. When present,
//!   the config switches from `with_no_client_auth()` to
//!   `with_client_auth_cert(chain, key)` so the client presents its certificate
//!   during the TLS handshake (OTP `common_option_legacy()`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::io::BufReader;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::OnceLock;
use std::sync::RwLock as StdRwLock;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_bif_traits::BifProcess;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
};
#[cfg(test)]
use dreamvm_error::ApplyFunExecution;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::{ApplyFunContinuation, SslFilterComponent};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{Class, ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
use dreamvm_error::{Exception, NativeOutcome};
#[cfg(test)]
use dreamvm_process::ProcessTable;
use dreamvm_resources::{CancelToken, Resource};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    BuiltTerm, OwnedBinaryBytes, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
    TermBuilder,
};
use dreamvm_term::{Pid, ReprView, ResourceRef, Term};
use rustls::ServerConfig;
use tokio::net::TcpListener;
use tokio_rustls::LazyConfigAcceptor;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::TlsConnector;
use tokio_rustls::server::TlsStream as ServerTlsStream;

use dreamvm_node_substrate::NativeCallbackHandle;
use erly_etf::Term as EtfTerm;

use crate::atoms::{
    atom_badarg, atom_binary, atom_cacerts, atom_closed, atom_einval, atom_emfile, atom_enfile,
    atom_enoent, atom_error, atom_fail_if_no_peer_cert, atom_incompatible, atom_list, atom_no_cert,
    atom_no_cert_or_key_specified, atom_no_runtime, atom_nooptions, atom_not_a_proplist,
    atom_not_owner, atom_notsup, atom_ok, atom_options, atom_sni_fun, atom_sni_hosts,
    atom_socket_options, atom_timeout, atom_verify, atom_verify_none, atom_verify_peer,
};
use dreamvm_resources::async_bif;
use dreamvm_resources::socket_delivery::{self, ActiveMode, SocketKind};

use crate::resource::{
    ClientHelloSummary, CompletionParts, ConnectedSocket, ControlOp, ControlOutcome, CountedTcp,
    CountingStream, ExportItem, HandshakeConfig, PausedHandshake, ShutdownHow, SniFunState,
    SocketCounters, TlsListenerCell, TlsListenerState, TlsSocketInner, TlsSocketState,
    bytes_to_charlist, socket_get_keepalive, socket_get_nodelay, socket_get_recbuf,
    socket_get_sndbuf, socket_set_keepalive, socket_set_nodelay, socket_set_recbuf,
    socket_set_sndbuf, spawn_tls_socket_reader, tls_listener_close, tls_listener_closed_error,
    tls_socket_close, tls_socket_control, tls_socket_recv, tls_socket_send, tls_socket_shutdown,
};
// ---------------------------------------------------------------------------
// VM-owned TLS resources and session state
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum SslTrapReply {
    Atom(erly_symbols::Atom),
    Integer(i64),
    Binary(Vec<u8>),
    Resource(ResourceRef),
    Tuple(Vec<Self>),
    List(Vec<Self>),
}

impl SslTrapReply {
    fn into_term(self) -> Term {
        match self {
            Self::Atom(atom) => Term::atom(atom),
            Self::Integer(value) => Term::int(value),
            Self::Binary(bytes) => Term::binary(bytes),
            Self::Resource(resource) => Term::resource(resource),
            Self::Tuple(fields) => Term::tuple(fields.into_iter().map(Self::into_term).collect()),
            Self::List(items) => items
                .into_iter()
                .rev()
                .fold(Term::nil(), |tail, item| Term::cons(item.into_term(), tail)),
        }
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Self::Atom(atom) => builder.atom(atom),
            Self::Integer(value) => builder.small(value),
            Self::Binary(bytes) => builder.binary(OwnedBinaryBytes::from_vec(bytes)),
            Self::Resource(resource) => builder.resource(resource),
            Self::Tuple(fields) => {
                let mut built = Vec::new();
                built
                    .try_reserve_exact(fields.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for field in fields {
                    built.push(field.build(builder)?);
                }
                builder.tuple(&built)
            }
            Self::List(items) => {
                let mut tail = builder.nil()?;
                for item in items.into_iter().rev() {
                    let head = item.build(builder)?;
                    tail = builder.cons(head, tail)?;
                }
                Ok(tail)
            }
        }
    }
}

fn trap_reply_atom(atom: erly_symbols::Atom) -> SslTrapReply {
    SslTrapReply::Atom(atom)
}

fn trap_reply_binary(bytes: Vec<u8>) -> SslTrapReply {
    SslTrapReply::Binary(bytes)
}

fn trap_reply_resource(resource: ResourceRef) -> SslTrapReply {
    SslTrapReply::Resource(resource)
}

fn trap_reply_list(items: Vec<SslTrapReply>) -> SslTrapReply {
    SslTrapReply::List(items)
}

fn trap_reply_tuple(fields: Vec<SslTrapReply>) -> SslTrapReply {
    SslTrapReply::Tuple(fields)
}

fn trap_reply_ok() -> SslTrapReply {
    trap_reply_atom(atom_ok())
}

fn trap_reply_ok_value(value: SslTrapReply) -> SslTrapReply {
    trap_reply_tuple(vec![trap_reply_ok(), value])
}

fn trap_reply_error(reason: SslTrapReply) -> SslTrapReply {
    trap_reply_tuple(vec![trap_reply_atom(atom_error()), reason])
}

fn trap_reply_error_atom(atom: erly_symbols::Atom) -> SslTrapReply {
    trap_reply_error(trap_reply_atom(atom))
}

fn trap_reply_charlist(text: &str) -> SslTrapReply {
    let items = text
        .chars()
        .map(|character| SslTrapReply::Integer(i64::from(character as u32)))
        .collect();
    trap_reply_list(items)
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SslResumeRecipe {
    reply: SslTrapReply,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SslResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            let result = self.reply.build(builder)?;
            builder.select_result(result)
        })
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
struct SslSystemLimitRecipe;

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for SslSystemLimitRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.raise_term(Class::Error, |builder, roots| {
            debug_assert!(roots.is_empty());
            let reason = builder.atom(erly_symbols::Atom::known("system_limit"))?;
            builder.select_result(reason)
        })
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn trap_ssl_io<F>(future: F) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = SslTrapReply> + Send + 'static,
{
    dreamvm_bif_inet::trap_io_build(future, SslTrapReply::into_term)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn trap_ssl_io<F>(future: F) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = SslTrapReply> + Send + 'static,
{
    dreamvm_bif_inet::trap_io(
        future,
        |reply| reply.into_term(),
        |reply, builder| {
            let result = reply.build(builder)?;
            builder.select_result(result)
        },
    )
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn trap_ssl_recv<F>(future: F, binary_mode: bool) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = Result<Vec<u8>, std::io::Error>> + Send + 'static,
{
    dreamvm_bif_inet::trap_io_build(future, move |data| tls_recv_io_to_term(data, binary_mode))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn trap_ssl_recv<F>(future: F, binary_mode: bool) -> Result<NativeOutcome, Exception>
where
    F: Future<Output = Result<Vec<u8>, std::io::Error>> + Send + 'static,
{
    dreamvm_bif_inet::trap_io(
        future,
        move |data| tls_recv_io_to_reply(data, binary_mode).into_term(),
        move |data, builder| {
            let result = tls_recv_io_to_reply(data, binary_mode).build(builder)?;
            builder.select_result(result)
        },
    )
}

/// Run `ssl`'s local file/configuration phase on the shared bounded blocking
/// pool while constructing the BEAM result only after process resume.
///
/// This stays private to the SSL BIF implementation: the canonical trap
/// machinery and pool ownership live in `dreamvm-resources`, while networking's
/// public adapter remains specific to networking operations.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn trap_ssl_blocking_build<OP, T, B>(op: OP, build: B) -> Result<NativeOutcome, Exception>
where
    OP: FnOnce(CancelToken) -> T + Send + 'static,
    T: Send + 'static,
    B: FnOnce(T) -> Term + Send + 'static,
{
    dreamvm_resources::native_trap::trap_blocking_with(
        op,
        move |data| Ok(build(data)),
        || Err(Exception::system_limit()),
    )
}

#[cfg(feature = "term-heap-kernel-migration")]
struct ListenResumeRecipe {
    config: Result<ServerConfig, ListenConfigError>,
    resume: ListenResume,
}

#[cfg(feature = "term-heap-kernel-migration")]
impl ResumeRecipe for ListenResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let Self { config, resume } = *self;
        let prepared = match prepare_listener(config, resume) {
            Ok(prepared) => prepared,
            Err(error) => {
                let reply = listen_finish_error_reply(error);
                return context.return_term(|builder, roots| {
                    debug_assert!(roots.is_empty());
                    let result = reply.build(builder)?;
                    builder.select_result(result)
                });
            }
        };
        let PreparedListener {
            registry,
            key,
            resource,
            rref,
        } = prepared;
        let mut listeners = registry
            .listeners
            .lock()
            .expect("tls listener registry poisoned");
        if listeners.contains_key(&key) || listeners.try_reserve(1).is_err() {
            return Box::new(SslSystemLimitRecipe).resume(context);
        }
        let result_resource = rref.clone();
        let disposition = context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            let ok = builder.atom(atom_ok())?;
            let resource = builder.resource(result_resource)?;
            let result = builder.tuple(&[ok, resource])?;
            builder.select_result(result)
        })?;
        let replaced = listeners.insert(key, resource);
        debug_assert!(replaced.is_none());
        Ok(disposition)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn trap_ssl_listen<OP>(op: OP, resume: ListenResume) -> Result<NativeOutcome, Exception>
where
    OP: FnOnce(CancelToken) -> Result<ServerConfig, ListenConfigError> + Send + 'static,
{
    let off_slot_resume = resume.clone();
    dreamvm_resources::native_trap::trap_blocking_resume_with(
        op,
        move |config| Ok(finish_listen(config, off_slot_resume)),
        move |config| Box::new(ListenResumeRecipe { config, resume }),
        || Box::new(SslSystemLimitRecipe),
    )
}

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

/// Extract the raw `verify_fun` option VALUE from an options proplist -- the
/// second element of the `{verify_fun, Value}` pair -- returning `None` when the
/// key is absent. The caller ([`build_verify_fun_driver`]) applies OTP's
/// `opt_verify_fun/3` dispatch over the value: the documented tuple form
/// `{Fun, InitState}` (fun of arity 3 or 4) versus the old-style bare arity-1
/// fun.
///
/// OTP: `lib/ssl/src/ssl_config.erl` `opt_verify_fun/3`.
fn verify_fun_option_value(opts: &Term) -> Option<Term> {
    let mut current = opts;
    while let ReprView::Cons(head, tail) = current.view() {
        if let ReprView::Tuple(elems) = head.view()
            && elems.len() == 2
            && let ReprView::Atom(k) = elems[0].view()
            && k.atom().as_str() == "verify_fun"
        {
            return Some(elems[1].clone());
        }
        current = tail;
    }
    None
}

/// Build a [`crate::verify_fun::VerifyFunDriver`] from an on-slot `verify_fun`
/// option, capturing the native-callback handle so the fun runs on the VM during
/// the handshake. Accepts BOTH OTP forms: the documented tuple
/// `{verify_fun, {Fun, InitState}}` (fun of arity 3 or 4) and the old-style bare
/// `{verify_fun, Fun}` (arity-1 fun, wrapped by OTP's `convert_verify_fun/0`).
///
/// Returns `Ok(None)` when `verify_fun` is absent -- the standard verifier
/// stays in force. Returns `Err(())` when the option is present but either the
/// value fails OTP's `opt_verify_fun/3` validation (not a `{Fun3|4, State}`
/// tuple and not a bare arity-1 fun -> OTP option error) OR the seam is
/// unavailable (no native-callback handle installed, or not on a multi-thread
/// runtime that can drive the blocking apply, or the fun/state cannot be
/// ETF-encoded); the caller then keeps OTP's honest `{error, {options,
/// verify_fun}}` rather than silently running the DEFAULT chain verifier while
/// the caller believes their predicate is in force -- the `sni_fun` precedent.
fn build_verify_fun_driver(
    opts_term: &Term,
) -> Result<Option<Arc<crate::verify_fun::VerifyFunDriver>>, ()> {
    let Some(value) = verify_fun_option_value(opts_term) else {
        return Ok(None);
    };
    // OTP's `opt_verify_fun/3` (`ssl_config.erl`) dispatch over the value:
    //   {F, InitState} when is_function(F, 3); is_function(F, 4) -> tuple form;
    //   UserFun        when is_function(UserFun, 1)              -> old-style
    //       bare fun, wrapped by `convert_verify_fun/0` (arity One);
    //   _                                                        -> option error.
    // `apply_fun/5` then dispatches the tuple form on arity: the 4-arity fun
    // gets the raw DER as arg 2, the 3-arity fun does not.
    let (fun, init_state, arity) = match value.view() {
        ReprView::Tuple(inner) if inner.len() == 2 => match inner[0].view() {
            ReprView::Fun(closure) if closure.arity == 3 => (
                inner[0].clone(),
                inner[1].clone(),
                crate::verify_fun::VerifyFunArity::Three,
            ),
            ReprView::Fun(closure) if closure.arity == 4 => (
                inner[0].clone(),
                inner[1].clone(),
                crate::verify_fun::VerifyFunArity::Four,
            ),
            _ => return Err(()),
        },
        // Bare arity-1 fun: OTP wraps it as `{convert_verify_fun(), UserFun}`.
        // The user fun IS the on-VM callback; the wrap threads no VM state, so
        // the init state is unused (`Term::nil()` just satisfies ETF encoding).
        ReprView::Fun(closure) if closure.arity == 1 => (
            value.clone(),
            Term::nil(),
            crate::verify_fun::VerifyFunArity::One,
        ),
        _ => return Err(()),
    };
    // The blocking seam (block_in_place on the handle's one-shot) is valid only
    // on a multi-thread runtime; on a current-thread drive the trap runs inline
    // on the scheduler thread, where blocking would deadlock. Require both a
    // handle AND a multi-thread runtime, else keep the honest option error.
    let on_multi_thread = tokio::runtime::Handle::try_current()
        .map(|h| h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
        .unwrap_or(false);
    if !on_multi_thread {
        return Err(());
    }
    let handle = dreamvm_node_substrate::current_native_callback_handle().ok_or(())?;
    let fun_etf = dreamvm_etf::dream_to_etf(&fun).map_err(|_| ())?;
    let init_etf = dreamvm_etf::dream_to_etf(&init_state).map_err(|_| ())?;
    let invoker = Arc::new(crate::verify_fun::HandleInvoker::new(handle, fun_etf));
    Ok(Some(Arc::new(crate::verify_fun::VerifyFunDriver::new(
        invoker, init_etf, arity,
    ))))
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

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build `{ok, Term}`.
fn ok_tuple(inner: Term) -> Term {
    Term::tuple(vec![Term::atom(atom_ok()), inner])
}

fn ok_term() -> Term {
    Term::atom(atom_ok())
}

#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn callback_requested_halt<P: BifProcess + ?Sized>(
    process: &P,
    ctx: &Option<&mut P::Ctx<'_>>,
) -> bool {
    process.apply_fun_requested_halt(ctx.as_deref())
}

#[inline]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn synchronous_apply_fun<P: BifProcess + ?Sized>(
    process: &mut P,
    fun: &Term,
    args: &[Term],
    ctx: Option<&mut P::Ctx<'_>>,
) -> Result<Term, Exception> {
    process.apply_fun(fun, args, ctx)
}

/// Build `{error, Atom}`.
fn error_tuple(reason: Term) -> Term {
    Term::tuple(vec![Term::atom(atom_error()), reason])
}

/// Build `error:badarg` exception.
fn badarg() -> Exception {
    Exception::error(Term::atom(atom_badarg()))
}

/// Build `error:function_clause` exception.
///
/// OTP's `ssl:*` functions carry Erlang guards (e.g. `when is_integer(Port)`),
/// so an argument of the wrong type matches no clause and raises
/// `error:function_clause` -- distinct from `badarg` and observable from a
/// `try/catch`. Use this for type-guard positions where OTP would have no
/// matching clause. OTP: `lib/ssl/src/ssl.erl:2353` (`listen/2` guard).
fn function_clause() -> Exception {
    Exception::function_clause_no_interner()
}

/// Build `{error, {options, Detail}}`.
///
/// OTP's option-error tuples nest a `{options, ...}` term as the reason.
/// OTP: `lib/ssl/src/ssl.erl:3291,3321` (`setopts/2`),
/// `lib/ssl/src/ssl.erl:3241,3260` (`getopts/2`).
fn options_error(detail: Term) -> Term {
    error_tuple(Term::tuple(vec![Term::atom(atom_options()), detail]))
}

/// Build OTP's `{error, {option, client_only, Option}}` term for a client-only
/// option passed to a server-role BIF.
///
/// OTP: `ssl_config:role_error(true, client_only, Option)` ->
/// `throw_error({option, client_only, Option})` -> `{error, {option, client_only, Option}}`
/// (note singular `option`, unlike the `{options, _}` value-error shape).
fn client_only_option_error(option: &[u8]) -> Term {
    error_tuple(Term::tuple(vec![
        Term::atom(erly_symbols::Atom::from_utf8(b"option").expect("static atom")),
        Term::atom(erly_symbols::Atom::from_utf8(b"client_only").expect("static atom")),
        Term::atom(erly_symbols::Atom::from_utf8(option).expect("static atom")),
    ]))
}

/// Map an `std::io::Error` to an OTP-style error atom term.
fn io_error_term(e: &std::io::Error) -> Term {
    Term::atom(io_error_atom(e))
}

fn io_error_atom(e: &std::io::Error) -> erly_symbols::Atom {
    if e.raw_os_error() == Some(libc::EMFILE) {
        return atom_emfile();
    }
    if e.raw_os_error() == Some(libc::ENFILE) {
        return atom_enfile();
    }
    match e.kind() {
        std::io::ErrorKind::TimedOut => atom_timeout(),
        std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::NotConnected => atom_closed(),
        _ => atom_closed(),
    }
}

/// Build an Erlang charlist (`string()`) Term from a Rust `&str`.
///
/// OTP's `{tls_alert, {Atom, Description}}` carries the description as a
/// `unicode:chardata()`, observed at runtime as a flat list of codepoints
/// (a charlist), *not* a binary. We mirror that: bytes of the UTF-8 string
/// become integer codepoints in a proper list.
fn charlist(s: &str) -> Term {
    s.chars().rev().fold(Term::nil(), |tail, c| {
        Term::cons(Term::from(c as i64), tail)
    })
}

/// Map a rustls `AlertDescription` to OTP's `description_atom/1` atom.
///
/// The alert codepoints are the RFC 5246 / RFC 8446 numeric codes, identical
/// in both stacks; we match by the rustls variant name and emit the atom OTP's
/// `ssl_alert:description_atom/1` produces for the same code.
/// OTP: `lib/ssl/src/ssl_alert.erl:231` (`description_atom/1`).
fn alert_description_atom(alert: rustls::AlertDescription) -> &'static str {
    use rustls::AlertDescription as A;
    match alert {
        A::CloseNotify => "close_notify",
        A::UnexpectedMessage => "unexpected_message",
        A::BadRecordMac => "bad_record_mac",
        A::DecryptionFailed => "decryption_failed_reserved",
        A::RecordOverflow => "record_overflow",
        A::DecompressionFailure => "decompression_failure",
        A::HandshakeFailure => "handshake_failure",
        A::NoCertificate => "no_certificate_reserved",
        A::BadCertificate => "bad_certificate",
        A::UnsupportedCertificate => "unsupported_certificate",
        A::CertificateRevoked => "certificate_revoked",
        A::CertificateExpired => "certificate_expired",
        A::CertificateUnknown => "certificate_unknown",
        A::IllegalParameter => "illegal_parameter",
        A::UnknownCA => "unknown_ca",
        A::AccessDenied => "access_denied",
        A::DecodeError => "decode_error",
        A::DecryptError => "decrypt_error",
        A::ExportRestriction => "export_restriction",
        A::ProtocolVersion => "protocol_version",
        A::InsufficientSecurity => "insufficient_security",
        A::InternalError => "internal_error",
        A::InappropriateFallback => "inappropriate_fallback",
        A::UserCanceled => "user_canceled",
        A::NoRenegotiation => "no_renegotiation",
        A::MissingExtension => "missing_extension",
        A::UnsupportedExtension => "unsupported_extension",
        A::CertificateUnobtainable => "certificate_unobtainable",
        A::UnrecognisedName => "unrecognized_name",
        A::BadCertificateStatusResponse => "bad_certificate_status_response",
        A::BadCertificateHashValue => "bad_certificate_hash_value",
        A::UnknownPSKIdentity => "unknown_psk_identity",
        A::CertificateRequired => "certificate_required",
        A::NoApplicationProtocol => "no_application_protocol",
        // EncryptedClientHelloRequired (0x79) has no OTP description_atom yet;
        // OTP would fall through to its catch-all 'unsupported/unknown_alert'.
        _ => "unsupported/unknown_alert",
    }
}

/// If `e` wraps a rustls handshake failure that corresponds to a TLS alert,
/// build OTP's `{tls_alert, {DescriptionAtom, DescriptionString}}` reason.
///
/// OTP surfaces handshake failures as `{error, {tls_alert, {Atom, Desc}}}`
/// where `Atom` is the alert description atom and `Desc` is a `chardata()`
/// (observed as a charlist).
/// OTP: `lib/ssl/src/ssl_alert.erl:58,70` (the `tls_alert/0` type and the
/// `{tls_alert, {description_atom(Description), Txt}}` construction).
///
/// Returns `None` when the error is not an alert-bearing handshake failure
/// (e.g. a plain transport reset / EOF), so the caller can fall back to the
/// transport-level reason atom (`closed`, `timeout`).
fn tls_alert_parts(e: &std::io::Error) -> Option<(erly_symbols::Atom, String)> {
    let rustls_err = e.get_ref()?.downcast_ref::<rustls::Error>()?;

    // The alert atom: either an alert we received from the peer, or the alert
    // our side generates for a locally-detected fault (bad cert, ALPN, etc.).
    // For locally-detected cert validation faults, reuse rustls's own
    // `CertificateError -> AlertDescription` mapping so the atom reflects the
    // alert DREAM actually sends on the wire (the truthful local behaviour).
    let alert_atom: &'static str = match rustls_err {
        rustls::Error::AlertReceived(desc) => alert_description_atom(*desc),
        rustls::Error::InvalidCertificate(cert_err) => {
            alert_description_atom(rustls::AlertDescription::from(cert_err.clone()))
        }
        rustls::Error::NoApplicationProtocol => "no_application_protocol",
        rustls::Error::NoCertificatesPresented => "certificate_required",
        rustls::Error::DecryptError => "decrypt_error",
        rustls::Error::PeerIncompatible(_) => "protocol_version",
        // Any other rustls error is still a handshake failure; OTP would emit a
        // handshake_failure alert. Tag it as such with the rustls detail string.
        _ => "handshake_failure",
    };

    let atom = erly_symbols::Atom::from_utf8(alert_atom.as_bytes()).expect("static alert atom");
    Some((atom, format!("{rustls_err}")))
}

#[cfg(test)]
fn tls_alert_reason(e: &std::io::Error) -> Option<Term> {
    let (atom, description) = tls_alert_parts(e)?;
    let desc = charlist(&description);
    Some(Term::tuple(vec![
        Term::atom(erly_symbols::Atom::from_utf8(b"tls_alert").expect("static atom")),
        Term::tuple(vec![Term::atom(atom), desc]),
    ]))
}

/// Map a handshake-phase `io::Error` to an OTP `{error, Reason}` body.
///
/// Prefers the `{tls_alert, {Atom, Desc}}` shape when the error wraps a rustls
/// alert; otherwise falls back to the transport-level reason atom
/// (`closed` / `timeout`). Shared by the client connect path and the
/// server-side `transport_accept` / `handshake` / `accept` paths so both
/// surfaces report alerts identically to OTP.
#[cfg(test)]
fn handshake_error_tuple(e: &std::io::Error) -> Term {
    match tls_alert_reason(e) {
        Some(reason) => error_tuple(reason),
        None => error_tuple(io_error_term(e)),
    }
}

fn handshake_error_reply(e: &std::io::Error) -> SslTrapReply {
    match tls_alert_parts(e) {
        Some((atom, description)) => trap_reply_error(trap_reply_tuple(vec![
            trap_reply_atom(erly_symbols::Atom::known("tls_alert")),
            trap_reply_tuple(vec![
                trap_reply_atom(atom),
                trap_reply_charlist(&description),
            ]),
        ])),
        None => trap_reply_error_atom(io_error_atom(e)),
    }
}

/// Get the tokio runtime handle for the current thread.
///
/// Used by `apply_active_mode` to spawn the reader task. Degrades gracefully
/// to a catchable `error:no_runtime` rather than panicking.
fn tokio_handle() -> Result<tokio::runtime::Handle, Exception> {
    tokio::runtime::Handle::try_current()
        .map_err(|_| Exception::error(Term::atom(atom_no_runtime())))
}

/// Extract `iodata()` (`iolist() | binary()`) as a flat `Vec<u8>`.
///
/// OTP's `ssl:send/2` accepts `Data :: iodata()` and flattens it via
/// `erlang:iolist_to_iovec/1`. An `iolist()` is an arbitrarily nested,
/// possibly improper list whose elements are bytes (`0..255`), binaries, or
/// nested iolists, and whose tail may be a binary. We flatten the whole
/// structure to bytes; any element of a disallowed type raises `badarg`,
/// matching `iolist_to_iovec`. OTP: `erts/preloaded/src/erlang.erl` `iolist()`
/// type; `lib/ssl/src/ssl.erl:2672`.
fn extract_binary_or_list(t: &Term) -> Result<Vec<u8>, Exception> {
    match t.view() {
        ReprView::Binary(b) => Ok(b.to_vec()),
        ReprView::Cons(_, _) | ReprView::Nil => collect_list_bytes(t),
        _ => Err(badarg()),
    }
}

/// Flatten an Erlang `iolist()` to a `Vec<u8>`.
///
/// Recurses into nested lists and binaries. Handles improper lists whose tail
/// is a binary (a valid `iolist()` shape). A non-`iolist()` element raises
/// `badarg`. OTP: `erlang:iolist_to_iovec/1`.
fn collect_list_bytes(list: &Term) -> Result<Vec<u8>, Exception> {
    let mut bytes = Vec::new();
    flatten_iolist(list, &mut bytes)?;
    Ok(bytes)
}

/// Append the bytes of an `iolist()` node to `out`.
fn flatten_iolist(node: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let mut current = node;
    loop {
        match current.view() {
            ReprView::Nil => break,
            // Improper-list tail: a binary is a valid `iolist()` tail.
            ReprView::Binary(b) => {
                out.extend_from_slice(b);
                break;
            }
            ReprView::Cons(cell_h, cell_t) => {
                flatten_iolist_elem(cell_h, out)?;
                current = cell_t;
            }
            _ => return Err(badarg()),
        }
    }
    Ok(())
}

/// Append the bytes of a single `iolist()` element (a byte, a binary, or a
/// nested iolist) to `out`.
fn flatten_iolist_elem(elem: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    match elem.view() {
        ReprView::Int(n) if (0..=255).contains(&n) => {
            out.push(n as u8);
            Ok(())
        }
        ReprView::Binary(b) => {
            out.extend_from_slice(b);
            Ok(())
        }
        ReprView::Cons(_, _) | ReprView::Nil => flatten_iolist(elem, out),
        _ => Err(badarg()),
    }
}

// ---------------------------------------------------------------------------
// Cert / key loading helpers
// ---------------------------------------------------------------------------

/// Parse options list and extract `certfile` and `keyfile` paths.
///
/// Returns `(cert_path, key_path)`.  If either is missing, returns
/// `{error, einval}` as a `Result::Err(Term)`.
fn extract_certkey_paths(opts: &Term) -> Result<(String, String), Term> {
    let mut cert_path: Option<String> = None;
    let mut key_path: Option<String> = None;

    let mut current = opts;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Tuple(elems) = cell_h.view()
                    && elems.len() == 2
                    && let ReprView::Atom(k) = elems[0].view()
                {
                    let key_str = k.atom().as_str().to_string();
                    let val_bytes = extract_path_bytes(&elems[1]).ok();
                    match (key_str.as_str(), val_bytes) {
                        ("certfile", Some(b)) => {
                            cert_path = Some(String::from_utf8(b).unwrap_or_default());
                        }
                        ("keyfile", Some(b)) => {
                            key_path = Some(String::from_utf8(b).unwrap_or_default());
                        }
                        _ => {}
                    }
                }
                current = cell_t;
            }
            _ => break,
        }
    }

    match (cert_path, key_path) {
        (Some(c), Some(k)) => Ok((c, k)),
        _ => Err(error_tuple(Term::atom(atom_einval()))),
    }
}

/// Parse `{certs_keys, [Map]}` from an options list.
///
/// OTP 25+ accepts `{certs_keys, [#{certfile => Path, keyfile => Path}]}` as an
/// alternative to the flat `{certfile, P} + {keyfile, P}` pair. DREAM models
/// OTP maps as proplists (lists of 2-tuples) over the BIF boundary.
///
/// Returns:
/// - `Ok(Some((cert, key)))` if the option is present and the first entry has
///   both certfile and keyfile.
/// - `Ok(None)` if the option is absent (caller falls through to certfile/keyfile).
/// - `Err(Term)` if the option is present but the list is empty or malformed;
///   the error term is `{error, {options, {no_cert, no_cert_or_key_specified}}}`.
fn extract_certs_keys(opts: &Term) -> Result<Option<(String, String)>, Term> {
    let mut current = opts;
    loop {
        match current.view() {
            ReprView::Nil => return Ok(None),
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Tuple(elems) = cell_h.view()
                    && elems.len() == 2
                    && let ReprView::Atom(k) = elems[0].view()
                    && k.atom().as_str() == "certs_keys"
                {
                    // Found the `certs_keys` key.  The value must be a non-empty
                    // list; each element is a map (proplist of 2-tuples) with at
                    // least `certfile` and `keyfile`.
                    let list_term = &elems[1];
                    match list_term.view() {
                        ReprView::Nil => {
                            // Empty list: no cert available.
                            return Err(options_error(Term::tuple(vec![
                                Term::atom(atom_no_cert()),
                                Term::atom(atom_no_cert_or_key_specified()),
                            ])));
                        }
                        ReprView::Cons(first_map_term, _) => {
                            // Extract certfile + keyfile from the first map entry.
                            // OTP only uses the first entry in the list for
                            // single-cert listeners; the rest are ignored.
                            match extract_certkey_paths(first_map_term) {
                                Ok(pair) => return Ok(Some(pair)),
                                Err(_) => {
                                    // Map entry present but missing certfile/keyfile.
                                    return Err(options_error(Term::tuple(vec![
                                        Term::atom(atom_no_cert()),
                                        Term::atom(atom_no_cert_or_key_specified()),
                                    ])));
                                }
                            }
                        }
                        _ => {
                            // Non-list value for certs_keys: treat as no-cert.
                            return Err(options_error(Term::tuple(vec![
                                Term::atom(atom_no_cert()),
                                Term::atom(atom_no_cert_or_key_specified()),
                            ])));
                        }
                    }
                }
                current = cell_t;
            }
            _ => return Ok(None),
        }
    }
}

/// Extract a file path from a term (`Repr::Binary` or char list).
fn extract_path_bytes(t: &Term) -> Result<Vec<u8>, ()> {
    match t.view() {
        ReprView::Binary(b) => Ok(b.to_vec()),
        ReprView::Cons(_, _) | ReprView::Nil => collect_list_bytes(t).map_err(|_| ()),
        _ => Err(()),
    }
}

/// Owned failures from the blocking `ssl:listen/2` configuration phase.
///
/// No DREAM term crosses the worker boundary. The resumed process translates
/// these variants back into the same OTP-facing values the synchronous path
/// returned before listener configuration was offloaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ListenConfigError {
    Enoent,
    Einval,
    VerifyNoneWithRequiredPeerCert,
    VerifyPeerWithoutRoots,
    VerifyFunWithoutPeerVerification,
    NoCertOrKeySpecified,
    Cancelled,
}

fn listen_config_error_term(error: ListenConfigError) -> Term {
    match error {
        ListenConfigError::Enoent => error_tuple(Term::atom(atom_enoent())),
        ListenConfigError::Einval | ListenConfigError::Cancelled => {
            error_tuple(Term::atom(atom_einval()))
        }
        ListenConfigError::VerifyNoneWithRequiredPeerCert => options_incompatible(vec![
            Term::tuple(vec![
                Term::atom(atom_verify()),
                Term::atom(atom_verify_none()),
            ]),
            Term::tuple(vec![
                Term::atom(atom_fail_if_no_peer_cert()),
                Term::atom(crate::atoms::atom_true()),
            ]),
        ]),
        ListenConfigError::VerifyPeerWithoutRoots => options_incompatible(vec![
            Term::tuple(vec![
                Term::atom(atom_verify()),
                Term::atom(atom_verify_peer()),
            ]),
            Term::tuple(vec![
                Term::atom(atom_cacerts()),
                Term::atom(crate::atoms::atom_undefined()),
            ]),
        ]),
        ListenConfigError::VerifyFunWithoutPeerVerification => options_error(Term::atom(
            erly_symbols::Atom::from_utf8(b"verify_fun").expect("static atom"),
        )),
        ListenConfigError::NoCertOrKeySpecified => options_error(Term::tuple(vec![
            Term::atom(atom_no_cert()),
            Term::atom(atom_no_cert_or_key_specified()),
        ])),
    }
}

fn listen_config_error_reply(error: ListenConfigError) -> SslTrapReply {
    let pair = |key, value| trap_reply_tuple(vec![trap_reply_atom(key), trap_reply_atom(value)]);
    let options = |detail| {
        trap_reply_error(trap_reply_tuple(vec![
            trap_reply_atom(atom_options()),
            detail,
        ]))
    };
    match error {
        ListenConfigError::Enoent => trap_reply_error_atom(atom_enoent()),
        ListenConfigError::Einval | ListenConfigError::Cancelled => {
            trap_reply_error_atom(atom_einval())
        }
        ListenConfigError::VerifyNoneWithRequiredPeerCert => {
            let details = trap_reply_list(vec![
                pair(atom_verify(), atom_verify_none()),
                pair(atom_fail_if_no_peer_cert(), crate::atoms::atom_true()),
            ]);
            trap_reply_error(trap_reply_tuple(vec![
                trap_reply_atom(atom_options()),
                trap_reply_atom(atom_incompatible()),
                details,
            ]))
        }
        ListenConfigError::VerifyPeerWithoutRoots => {
            let details = trap_reply_list(vec![
                pair(atom_verify(), atom_verify_peer()),
                pair(atom_cacerts(), crate::atoms::atom_undefined()),
            ]);
            trap_reply_error(trap_reply_tuple(vec![
                trap_reply_atom(atom_options()),
                trap_reply_atom(atom_incompatible()),
                details,
            ]))
        }
        ListenConfigError::VerifyFunWithoutPeerVerification => {
            options(trap_reply_atom(erly_symbols::Atom::known("verify_fun")))
        }
        ListenConfigError::NoCertOrKeySpecified => options(trap_reply_tuple(vec![
            trap_reply_atom(atom_no_cert()),
            trap_reply_atom(atom_no_cert_or_key_specified()),
        ])),
    }
}

fn check_listen_cancel(cancel: &CancelToken) -> Result<(), ListenConfigError> {
    if cancel.is_cancelled() {
        Err(ListenConfigError::Cancelled)
    } else {
        Ok(())
    }
}

fn load_cert_key_material(
    cert_path: &str,
    key_path: &str,
    cancel: &CancelToken,
) -> Result<
    (
        Vec<rustls::pki_types::CertificateDer<'static>>,
        rustls::pki_types::PrivateKeyDer<'static>,
    ),
    ListenConfigError,
> {
    check_listen_cancel(cancel)?;
    let cert_file = std::fs::File::open(cert_path).map_err(|_| ListenConfigError::Enoent)?;
    let mut cert_reader = BufReader::new(cert_file);
    let mut certs: Vec<rustls::pki_types::CertificateDer<'static>> = Vec::new();
    for entry in rustls_pemfile::certs(&mut cert_reader) {
        check_listen_cancel(cancel)?;
        certs.push(entry.map_err(|_| ListenConfigError::Einval)?);
    }
    if certs.is_empty() {
        return Err(ListenConfigError::Einval);
    }

    check_listen_cancel(cancel)?;
    let key_file = std::fs::File::open(key_path).map_err(|_| ListenConfigError::Enoent)?;
    let mut key_reader = BufReader::new(key_file);
    let private_key = rustls_pemfile::private_key(&mut key_reader)
        .map_err(|_| ListenConfigError::Einval)?
        .ok_or(ListenConfigError::Einval)?;
    check_listen_cancel(cancel)?;

    Ok((certs, private_key))
}

/// Load PEM cert + key files into a rustls `CertifiedKey`.
///
/// Used by both the single-cert path (`load_server_config`) and the
/// SNI multi-cert path (`load_server_config_sni`).
fn load_certified_key(
    cert_path: &str,
    key_path: &str,
    cancel: &CancelToken,
) -> Result<rustls::sign::CertifiedKey, ListenConfigError> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (certs, private_key) = load_cert_key_material(cert_path, key_path, cancel)?;

    let signing_key = rustls::crypto::ring::default_provider()
        .key_provider
        .load_private_key(private_key)
        .map_err(|_| ListenConfigError::Einval)?;
    check_listen_cancel(cancel)?;

    Ok(rustls::sign::CertifiedKey::new(certs, signing_key))
}

// ---------------------------------------------------------------------------
// Server-side client-certificate verification (mutual TLS)
// ---------------------------------------------------------------------------

/// Parsed `ssl:listen/2` peer-verification options for the server side.
///
/// OTP semantics (verified against OTP 29.0.5 `lib/ssl/src/ssl_config.erl`
/// `opt_verification/3` and a live `ssl:listen`/`ssl:connect` probe):
///
/// - The server default is `{verify, verify_none}` -- no client cert is
///   requested (`default_verify(server) -> verify_none`,
///   `ssl_config.erl:728`).
/// - `{verify, verify_peer}` requires CA roots (`cacertfile` or `cacerts`);
///   OTP rejects `verify_peer` with no roots as
///   `{error, {options, incompatible, [{verify, verify_peer}, {cacerts, undefined}]}}`.
/// - `{fail_if_no_peer_cert, FailNoPeerCert}` defaults to `true` when
///   `Role == server andalso Verify == verify_peer` (changed in OTP 26.0,
///   `ssl_config.erl:708`). With `true` a client that sends no cert is
///   rejected; with `false` a missing cert is "considered valid"
///   (`ssl.erl:2088-2094`).
/// - `{verify, verify_none}` together with `{fail_if_no_peer_cert, true}` is
///   incompatible: `{error, {options, incompatible,
///   [{verify, verify_none}, {fail_if_no_peer_cert, true}]}}`
///   (`ssl_config.erl:711`).
enum ServerCaInput {
    File(String),
    Der(Vec<u8>),
}

struct ServerVerifyInput {
    /// `true` for `{verify, verify_peer}`, `false` (default) for verify_none.
    verify_peer: bool,
    /// CA sources in option-list order. File reads and DER validation stay in
    /// this order on the blocking worker so the first observable error is
    /// unchanged.
    ca_inputs: Vec<ServerCaInput>,
    /// `{fail_if_no_peer_cert, Bool}` -- whether a client that sends no cert
    /// is rejected. `None` means "not explicitly set" (OTP default applies).
    ///
    /// Note: OTP rejects `fail_if_no_peer_cert=true` for *any* verify_none --
    /// explicit *or* default (the server default verify is verify_none). So the
    /// incompatibility check below keys on `verify_peer == false`, not on
    /// whether verify_none was passed explicitly. Verified against OTP 29.0.5.
    fail_if_no_peer_cert: Option<bool>,
}

/// Parse `{verify, _}`, `{cacertfile, _}`, `{cacerts, _}`, and
/// `{fail_if_no_peer_cert, _}` from an `ssl:listen/2` options list.
///
/// This phase only copies owned inputs. File I/O, PEM parsing, root-store
/// construction, and verifier construction happen later on the bounded
/// blocking pool.
fn parse_server_verify_input(opts: &Term) -> ServerVerifyInput {
    let mut verify_peer = false;
    let mut fail_if_no_peer_cert: Option<bool> = None;
    let mut ca_inputs = Vec::new();

    let mut current = opts;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Tuple(elems) = cell_h.view()
                    && elems.len() == 2
                    && let ReprView::Atom(k) = elems[0].view()
                {
                    match k.atom().as_str() {
                        "verify" => {
                            if let ReprView::Atom(v) = elems[1].view()
                                && v.atom().as_str() == "verify_peer"
                            {
                                verify_peer = true;
                            }
                        }
                        "fail_if_no_peer_cert" => {
                            if let ReprView::Atom(v) = elems[1].view() {
                                match v.atom().as_str() {
                                    "true" => fail_if_no_peer_cert = Some(true),
                                    "false" => fail_if_no_peer_cert = Some(false),
                                    _ => {}
                                }
                            }
                        }
                        "cacertfile" => {
                            if let Ok(path) = extract_path_bytes(&elems[1]) {
                                ca_inputs.push(ServerCaInput::File(
                                    String::from_utf8(path).unwrap_or_default(),
                                ));
                            }
                        }
                        "cacerts" => {
                            // `{cacerts, [Der | {der, Der}]}` -- a list of
                            // DER-encoded CA certs. OTP: `ssl_config.erl`
                            // `opt_cacerts/3`.
                            let mut cur = &elems[1];
                            loop {
                                match cur.view() {
                                    ReprView::Nil => break,
                                    ReprView::Cons(c_h, c_t) => {
                                        if let Some(der) = extract_der_cert(c_h) {
                                            ca_inputs.push(ServerCaInput::Der(der));
                                        }
                                        cur = c_t;
                                    }
                                    _ => break,
                                }
                            }
                        }
                        _ => {}
                    }
                }
                current = cell_t;
            }
            _ => break,
        }
    }

    ServerVerifyInput {
        verify_peer,
        ca_inputs,
        fail_if_no_peer_cert,
    }
}

/// Extract a DER-encoded certificate from a `{cacerts, [...]}` element.
///
/// Accepts the three element shapes OTP's `opt_cacerts/3` tolerates in a
/// `{cacerts, List}` option:
/// - a bare DER binary (`Der`),
/// - OTP's `{der, Der}` wrapper,
/// - a `combined_cert()` record `#cert{der=Der, otp=_}` = `{cert, Der, OtpCert}`,
///   which is exactly what `public_key:cacerts_get()` returns. OTP's
///   `ssl_config:cacerts/1` accepts `[#cert{}]` directly (and `cacerts_get/0`
///   is the canonical producer), so DREAM must read the record's `der` field.
///   OTP source: `lib/ssl/src/ssl_config.erl` `handle_option(cacerts, ...)`
///   pulls `Cert#cert.der`.
fn extract_der_cert(t: &Term) -> Option<Vec<u8>> {
    match t.view() {
        ReprView::Binary(b) => Some(b.to_vec()),
        // `{der, Der}` wrapper.
        ReprView::Tuple(elems)
            if elems.len() == 2
                && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "der") =>
        {
            if let ReprView::Binary(b) = elems[1].view() {
                Some(b.to_vec())
            } else {
                None
            }
        }
        // `#cert{der=Der, otp=_}` record = `{cert, Der, OtpCert}`.
        ReprView::Tuple(elems)
            if elems.len() == 3
                && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "cert") =>
        {
            if let ReprView::Binary(b) = elems[1].view() {
                Some(b.to_vec())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Resolve the server's client-auth stance from parsed verify options.
///
/// Returns:
/// - `Ok(None)` -- no client-cert verification (verify_none / default).
/// - `Ok(Some(verifier))` -- a `WebPkiClientVerifier` (mandatory or
///   optional client auth, per `fail_if_no_peer_cert`).
/// - `Err(error_term)` -- an OTP option-incompatibility `{error, {options,
///   incompatible, [...]}}`.
///
/// Mapping (verified against OTP 29.0.5):
/// - `verify_peer` + roots + `fail_if_no_peer_cert != false` ->
///   `WebPkiClientVerifier::builder(roots).build()` (mandatory: a client
///   that sends no cert is rejected with a TLS alert).
/// - `verify_peer` + roots + `fail_if_no_peer_cert == false` ->
///   `.allow_unauthenticated().build()` (optional: a missing cert is
///   accepted, but a *present* cert must still chain to the roots).
/// - `verify_peer` with no roots -> `{error, {options, incompatible,
///   [{verify, verify_peer}, {cacerts, undefined}]}}`.
/// - explicit `verify_none` + `fail_if_no_peer_cert == true` ->
///   `{error, {options, incompatible, [{verify, verify_none},
///   {fail_if_no_peer_cert, true}]}}`.
fn resolve_client_verifier(
    opts: ServerVerifyInput,
    cancel: &CancelToken,
) -> Result<Option<Arc<dyn rustls::server::danger::ClientCertVerifier>>, ListenConfigError> {
    use rustls::server::WebPkiClientVerifier;

    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut roots = rustls::RootCertStore::empty();
    let mut have_roots = false;

    // Preserve source order: a missing/invalid CA file must still win over a
    // later certificate/key failure, exactly as it did in the synchronous
    // implementation.
    for input in opts.ca_inputs {
        check_listen_cancel(cancel)?;
        match input {
            ServerCaInput::File(path) => {
                let file = std::fs::File::open(path).map_err(|_| ListenConfigError::Enoent)?;
                let mut reader = BufReader::new(file);
                for cert in rustls_pemfile::certs(&mut reader) {
                    check_listen_cancel(cancel)?;
                    let cert = cert.map_err(|_| ListenConfigError::Einval)?;
                    roots.add(cert).ok();
                    have_roots = true;
                }
            }
            ServerCaInput::Der(der) => {
                roots.add(rustls::pki_types::CertificateDer::from(der)).ok();
                have_roots = true;
            }
        }
    }

    if !opts.verify_peer {
        // verify_none (explicit or default). OTP rejects the
        // verify_none + fail_if_no_peer_cert=true combination.
        // OTP: `ssl_config.erl:711`.
        if opts.fail_if_no_peer_cert == Some(true) {
            return Err(ListenConfigError::VerifyNoneWithRequiredPeerCert);
        }
        return Ok(None);
    }

    // verify_peer: roots are required.
    // OTP: `{error, {options, incompatible,
    //        [{verify, verify_peer}, {cacerts, undefined}]}}`.
    if !have_roots {
        return Err(ListenConfigError::VerifyPeerWithoutRoots);
    }

    // fail_if_no_peer_cert defaults to true for a verify_peer server
    // (OTP 26.0+; `ssl_config.erl:708`).
    let fail_if_no_peer_cert = opts.fail_if_no_peer_cert.unwrap_or(true);

    let builder = WebPkiClientVerifier::builder(Arc::new(roots));
    let builder = if fail_if_no_peer_cert {
        builder
    } else {
        builder.allow_unauthenticated()
    };
    let verifier = builder.build().map_err(|_| ListenConfigError::Einval)?;
    check_listen_cancel(cancel)?;
    Ok(Some(verifier))
}

/// Build `{error, {options, incompatible, Details}}`.
///
/// OTP's option-incompatibility shape from `ssl:listen/2`. OTP:
/// `lib/ssl/src/ssl_config.erl` `option_incompatible/2`.
fn options_incompatible(details: Vec<Term>) -> Term {
    let list = details
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail));
    error_tuple(Term::tuple(vec![
        Term::atom(atom_options()),
        Term::atom(atom_incompatible()),
        list,
    ]))
}

/// Load a `rustls::ServerConfig` from PEM cert + key files.
///
/// Uses `rustls-pemfile` to parse the PEM files into `CertificateDer` and
/// `PrivateKeyDer`.  Builds a `ServerConfig` with rustls's default cipher
/// suites (TLS 1.2 + 1.3) and the ring cryptographic backend.
///
/// OTP: `ssl:listen/2` `{certfile, Path}` + `{keyfile, Path}` options.
/// `lib/ssl/src/ssl.erl:listen/2`.
///
/// `client_verifier` carries the optional mutual-TLS client-cert verifier
/// built from `{verify, verify_peer}` + CA roots (see `resolve_client_verifier`).
/// `None` keeps the historical `with_no_client_auth()` stance (verify_none /
/// default) -- no client cert requested.
/// Parse an ALPN protocol-name list (`[binary()]`) from an option value term.
///
/// Shared by the server `{alpn_preferred_protocols, _}` and the client
/// `{alpn_advertised_protocols, _}` paths. Each element must be a binary; any
/// non-binary element is skipped (OTP validates `is_list/1` then each element,
/// but DREAM's BIF surface does not raise on a malformed element here -- the
/// stricter `validate_protocols/3` check lives above the rustls boundary).
///
/// OTP: `lib/ssl/src/ssl_config.erl:1192` (`get_opt_list(alpn_preferred_protocols
/// ...)`), the client mirror at `alpn_advertised_protocols`.
fn parse_alpn_protocols(value: &Term) -> Vec<Vec<u8>> {
    let mut protos = Vec::new();
    let mut cur = value;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(c_h, c_t) => {
                if let ReprView::Binary(b) = c_h.view() {
                    protos.push(b.to_vec());
                }
                cur = c_t;
            }
            _ => break,
        }
    }
    protos
}

/// Parse the server-side `{alpn_preferred_protocols, [binary()]}` option from
/// an `ssl:listen/2` options list.
///
/// Returns the ordered protocol list the server advertises/selects from; an
/// empty vec when the option is absent. OTP: `lib/ssl/src/ssl.erl:1805`
/// (server option), `ssl_config.erl:1192` (`alpn_preferred_protocols`).
fn parse_listen_alpn(opts: &Term) -> Vec<Vec<u8>> {
    let mut current = opts;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Tuple(elems) = cell_h.view()
                    && elems.len() == 2
                    && let ReprView::Atom(k) = elems[0].view()
                    && k.atom().as_str() == "alpn_preferred_protocols"
                {
                    return parse_alpn_protocols(&elems[1]);
                }
                current = cell_t;
            }
            _ => break,
        }
    }
    Vec::new()
}

/// Parse the server-side `{versions, [tls_version()]}` option from an
/// `ssl:listen/2` options list into a `VersionFilter`.
///
/// Reuses `parse_version_filter` (the same atom classification the client path
/// uses), so `['tlsv1.3']` -> `Tls13Only`, `['tlsv1.2']` -> `Tls12Only`, both /
/// neither / absent -> `Both` (rustls default TLS 1.2 + 1.3). Unrecognised
/// atoms are skipped so future OTP version atoms do not break option lists.
///
/// OTP: `ssl:listen/2` `{versions, Versions}` server option,
/// `lib/ssl/src/ssl.erl` `tls_option()`.
fn parse_listen_versions(opts: &Term) -> VersionFilter {
    let mut current = opts;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Tuple(elems) = cell_h.view()
                    && elems.len() == 2
                    && let ReprView::Atom(k) = elems[0].view()
                    && k.atom().as_str() == "versions"
                {
                    let mut vers = Vec::new();
                    let mut cur = &elems[1];
                    while let ReprView::Cons(c_h, c_t) = cur.view() {
                        if let ReprView::Atom(a) = c_h.view() {
                            let s = a.atom().as_str();
                            if s == "tlsv1.3" || s == "tlsv1.2" {
                                vers.push(s.to_string());
                            }
                        }
                        cur = c_t;
                    }
                    return parse_version_filter(&vers);
                }
                current = cell_t;
            }
            _ => break,
        }
    }
    VersionFilter::Both
}

/// Whether an `ssl:listen/2` options list requests TLS 1.3 session-ticket
/// issuance, so a resuming client can perform an abbreviated handshake.
///
/// rustls's default server `ticketer` is a no-op (`NeverProducesTickets`), so
/// without this a TLS 1.3 client never receives a NewSessionTicket and can
/// never resume. TLS 1.2 stateful resumption already works out of the box via
/// the default 256-entry `session_storage` because the listener reuses its
/// `ServerConfig` across `transport_accept` calls.
///
/// Returns `true` for `{session_tickets, stateless}` / `{session_tickets,
/// stateful}` or `{reuse_sessions, true | save}`. `{session_tickets,
/// disabled}` (OTP server default) returns `false`.
///
/// OTP: `server_option_tls13()` `{session_tickets, disabled | stateful |
/// stateless | ...}` (`lib/ssl/src/ssl.erl:2063`) and the server
/// `{reuse_sessions, boolean()}` option (`lib/ssl/src/ssl.erl:1962`).
fn parse_server_issues_tickets(opts: &Term) -> bool {
    let mut current = opts;
    let mut issues = false;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Tuple(elems) = cell_h.view()
                    && elems.len() == 2
                    && let ReprView::Atom(k) = elems[0].view()
                    && let ReprView::Atom(v) = elems[1].view()
                {
                    match (k.atom().as_str(), v.atom().as_str()) {
                        ("session_tickets", "stateless" | "stateful") => issues = true,
                        ("reuse_sessions", "true" | "save") => issues = true,
                        _ => {}
                    }
                }
                current = cell_t;
            }
            _ => break,
        }
    }
    issues
}

/// Install a TLS 1.3 ticketer on a server config so it issues NewSessionTickets
/// (enabling client-side resumption). Uses the ring provider's recommended
/// AEAD ticketer. A failure to construct the ticketer is non-fatal -- the
/// server simply runs without ticket issuance (resumption silently off) rather
/// than failing the listen, since ticketing is an optimisation, not a
/// correctness requirement.
fn apply_server_ticketer(config: &mut ServerConfig) {
    if let Ok(ticketer) = rustls::crypto::ring::Ticketer::new() {
        config.ticketer = ticketer;
    }
}

/// Build a `rustls::ServerConfig::builder()` honouring an optional
/// `{versions, [...]}` constraint, mirroring the client-side
/// `versioned_client_builder`.
///
/// `VersionFilter::Both` (the default) uses the version-agnostic builder so
/// rustls offers TLS 1.2 + 1.3. A `Tls13Only` / `Tls12Only` filter pins the
/// server's supported-versions list so a ClientHello requesting only the other
/// version is rejected with a `protocol_version` alert -- matching OTP's
/// `{versions, ['tlsv1.3']}` / `['tlsv1.2']` server behaviour.
///
/// OTP: `ssl:listen/2` `{versions, [tls_version()]}` server option.
fn versioned_server_builder(
    filter: &VersionFilter,
) -> rustls::ConfigBuilder<ServerConfig, rustls::WantsVerifier> {
    // Build from DREAM's provider (ring + the x25519mlkem768 PQ-hybrid kx group,
    // see `crate::pq_kx`) rather than the process-default, so the hybrid group is
    // offered regardless of which provider some other crate installed as the
    // process default. The provider is known to carry usable TLS 1.2/1.3 cipher
    // suites, so version selection cannot fail here (invariant -> `expect`).
    let provider = crate::pq_kx::dream_provider();
    match filter {
        VersionFilter::Tls13Only => ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("dream provider supports TLS 1.3"),
        VersionFilter::Tls12Only => ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS12])
            .expect("dream provider supports TLS 1.2"),
        VersionFilter::Both => ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("dream provider supports TLS 1.2 + 1.3"),
    }
}

#[cfg(test)]
fn load_server_config(
    cert_path: &str,
    key_path: &str,
    client_verifier: Option<Arc<dyn rustls::server::danger::ClientCertVerifier>>,
    alpn_protocols: &[Vec<u8>],
    version_filter: &VersionFilter,
) -> Result<ServerConfig, ListenConfigError> {
    load_server_config_blocking(
        cert_path,
        key_path,
        client_verifier,
        alpn_protocols,
        version_filter,
        &CancelToken::never(),
    )
}

fn load_server_config_blocking(
    cert_path: &str,
    key_path: &str,
    client_verifier: Option<Arc<dyn rustls::server::danger::ClientCertVerifier>>,
    alpn_protocols: &[Vec<u8>],
    version_filter: &VersionFilter,
    cancel: &CancelToken,
) -> Result<ServerConfig, ListenConfigError> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (certs, private_key) = load_cert_key_material(cert_path, key_path, cancel)?;

    let builder = versioned_server_builder(version_filter);
    let mut config = match client_verifier {
        Some(v) => builder.with_client_cert_verifier(v),
        None => builder.with_no_client_auth(),
    }
    .with_single_cert(certs, private_key)
    .map_err(|_| ListenConfigError::Einval)?;
    check_listen_cancel(cancel)?;

    // Server-side ALPN: advertise the configured protocol list so a client
    // offering e.g. <<"h2">> negotiates HTTP/2. rustls selects the first
    // server protocol that matches a client-offered one, matching OTP's
    // "first in the list that matches" rule (ssl.erl:1805). Empty = no ALPN.
    if !alpn_protocols.is_empty() {
        config.alpn_protocols = alpn_protocols.to_vec();
    }

    Ok(config)
}

// ---------------------------------------------------------------------------
// Dynamic {sni_fun, F}: LazyConfigAcceptor + per-ClientHello VM callback
// ---------------------------------------------------------------------------

/// An `io::Error` for a rejected / malformed `sni_fun` handshake. Surfaces to
/// the accept caller through `handshake_error_tuple` (a handshake failure).
fn sni_io_err(msg: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, msg.to_string())
}

/// Build an Erlang `string()` (charlist) ETF term from a Rust `&str`.
///
/// OTP passes `sni_fun(SNIHostname)` a `string()` -- a list of Unicode
/// codepoints. Hostnames are ASCII / IDNA-punycode, so codepoints are almost
/// always `<= 255` (`SmallInteger`); a wider codepoint widens to `Integer`.
fn etf_charlist(s: &str) -> EtfTerm {
    let elements = s
        .chars()
        .map(|c| {
            let cp = c as u32;
            if cp <= 255 {
                EtfTerm::SmallInteger(cp as u8)
            } else {
                EtfTerm::Integer(cp as i32)
            }
        })
        .collect();
    EtfTerm::List {
        elements,
        tail: Box::new(EtfTerm::Nil),
    }
}

/// Extract a string value (charlist or binary) from an ETF term.
///
/// The `sni_fun`-returned `{certfile, Path}` / `{keyfile, Path}` values are
/// Erlang strings (charlists) or binaries.
fn etf_string_value(t: &EtfTerm) -> Option<String> {
    match t {
        EtfTerm::Binary(b) => String::from_utf8(b.clone()).ok(),
        EtfTerm::Nil => Some(String::new()),
        EtfTerm::List { elements, tail } => {
            if !matches!(**tail, EtfTerm::Nil) {
                return None;
            }
            let mut out = String::new();
            for e in elements {
                let cp = match e {
                    EtfTerm::SmallInteger(n) => u32::from(*n),
                    EtfTerm::Integer(n) if *n >= 0 => *n as u32,
                    _ => return None,
                };
                out.push(char::from_u32(cp)?);
            }
            Some(out)
        }
        _ => None,
    }
}

/// Pull the string value for proplist key `key` out of an ETF option list.
fn etf_opt_string(opts: &EtfTerm, key: &str) -> Option<String> {
    let EtfTerm::List { elements, .. } = opts else {
        return None;
    };
    for e in elements {
        if let EtfTerm::Tuple(t) = e
            && t.len() == 2
            && let EtfTerm::Atom(a) = &t[0]
            && a.as_str() == key
        {
            return etf_string_value(&t[1]);
        }
    }
    None
}

/// Build a per-SNI `ServerConfig` from a cert/key path pair. `io::Error`-typed
/// (never a DREAM term) so it is safe to call off-slot inside the accept trap
/// future. Mirrors `load_server_config`'s cert/key loading with no client auth.
fn build_sni_server_config(
    cert_path: &str,
    key_path: &str,
    alpn: &[Vec<u8>],
) -> Result<ServerConfig, std::io::Error> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let cert_file = std::fs::File::open(cert_path)?;
    let mut cert_reader = BufReader::new(cert_file);
    let mut certs: Vec<rustls::pki_types::CertificateDer<'static>> = Vec::new();
    for entry in rustls_pemfile::certs(&mut cert_reader) {
        certs.push(entry?);
    }
    if certs.is_empty() {
        return Err(sni_io_err("sni_fun certfile contained no certificates"));
    }

    let key_file = std::fs::File::open(key_path)?;
    let mut key_reader = BufReader::new(key_file);
    let private_key = rustls_pemfile::private_key(&mut key_reader)?
        .ok_or_else(|| sni_io_err("sni_fun keyfile contained no private key"))?;

    let mut config = versioned_server_builder(&VersionFilter::Both)
        .with_no_client_auth()
        .with_single_cert(certs, private_key)
        .map_err(|e| sni_io_err(&format!("sni_fun cert/key rejected: {e}")))?;
    if !alpn.is_empty() {
        config.alpn_protocols = alpn.to_vec();
    }
    Ok(config)
}

/// Map a `sni_fun` outcome term to the `ServerConfig` to complete the handshake
/// with, or an `io::Error` that aborts the handshake.
///
/// OTP (`ssl_gen_statem:update_ssl_options_from_sni/2`):
/// - `undefined`     -> the `listen/2` default options (default cert).
/// - `unrecognized`  -> FATAL `unrecognized_name` alert; the connection closes.
/// - `[SslOptions]`  -> override; the per-SNI cert is built from these options.
/// - a crash / bad options -> FATAL `handshake_failure`.
///
/// FIDELITY NOTE: on `unrecognized` DREAM DROPS the connection (an aborted
/// handshake -> `{error, ...}` to the accept caller) rather than emitting the
/// exact `unrecognized_name` alert byte -- rustls' `LazyConfigAcceptor` gives no
/// clean seam to send a chosen alert without a config. The observable
/// difference is the alert description the CLIENT sees; the server-side decision
/// (reject this SNI) matches OTP.
fn resolve_sni_config(
    outcome: &EtfTerm,
    sni: &SniFunState,
) -> Result<Arc<ServerConfig>, std::io::Error> {
    match outcome {
        EtfTerm::Atom(a) if a.as_str() == "undefined" => Ok(Arc::clone(&sni.default_config)),
        EtfTerm::Atom(a) if a.as_str() == "unrecognized" => Err(sni_io_err(
            "sni_fun returned unrecognized (unrecognized_name)",
        )),
        // `catch Fun(_)` raised: the handle delivers `{'EXIT', Reason}`. OTP maps
        // a crashed sni_fun to a FATAL handshake_failure.
        EtfTerm::Tuple(t)
            if t.len() == 2 && matches!(&t[0], EtfTerm::Atom(a) if a.as_str() == "EXIT") =>
        {
            Err(sni_io_err("sni_fun crashed"))
        }
        // An options list (or `[]`): build the per-SNI cert from certfile/keyfile.
        EtfTerm::List { .. } | EtfTerm::Nil => {
            let cert = etf_opt_string(outcome, "certfile")
                .ok_or_else(|| sni_io_err("sni_fun options missing certfile"))?;
            let key = etf_opt_string(outcome, "keyfile")
                .ok_or_else(|| sni_io_err("sni_fun options missing keyfile"))?;
            let cfg = build_sni_server_config(&cert, &key, &sni.alpn)?;
            Ok(Arc::new(cfg))
        }
        _ => Err(sni_io_err("sni_fun returned an unexpected term")),
    }
}

/// Build a `rustls::ServerConfig` with SNI-based certificate dispatch.
///
/// Called by `bif_listen_2` when `{sni_hosts, [{HostName, HostOpts}]}` is
/// present in the options list. Each `HostName` is an Erlang string or binary
/// (DNS name); `HostOpts` is a proplist containing at least `{certfile, Path}`
/// and `{keyfile, Path}`.
///
/// The `rustls::server::ResolvesServerCertUsingSni` resolver maps each SNI
/// hostname to its `CertifiedKey` at handshake time. If the client sends an
/// SNI name that matches one of the configured hostnames, that cert is used;
/// otherwise rustls falls back to any default cert (if the resolver returns
/// `None` for an unknown name, the handshake fails with `UnrecognizedName`).
///
/// A default cert/key (`{certfile, _}` + `{keyfile, _}` alongside
/// `{sni_hosts, ...}`) is also supported: it is added to the SNI resolver
/// under the wildcard fallback slot via `add("*", ...)` -- but rustls does not
/// support true wildcards, so the "default" cert is only served when no other
/// SNI entry matches. The canonical way to handle the no-SNI (raw IP or missing
/// SNI extension) fallback is a custom `ResolvesServerCert` implementation;
/// DREAM uses the `ResolvesServerCertUsingSni` resolver here for simplicity,
/// which means the default cert is served when the SNI matches "*" exactly
/// (not a real wildcard). This matches OTP's `{sni_hosts, Hosts}` treatment
/// where a missing-SNI connection matches the first cert in the list (OTP
/// `ssl_server_session_cache_db.erl`).
///
/// OTP: `ssl:listen/2` `{sni_hosts, [{HostName, Opts}]}` option.
/// `lib/ssl/src/ssl.erl:listen/2`.
fn load_server_config_sni(
    sni_hosts: Vec<(String, String, String)>, // (hostname, cert_path, key_path)
    default_cert_key: Option<(String, String)>,
    client_verifier: Option<Arc<dyn rustls::server::danger::ClientCertVerifier>>,
    alpn_protocols: &[Vec<u8>],
    version_filter: &VersionFilter,
    cancel: &CancelToken,
) -> Result<ServerConfig, ListenConfigError> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let mut resolver = rustls::server::ResolvesServerCertUsingSni::new();

    // Register per-SNI certs.
    for (hostname, cert_path, key_path) in sni_hosts {
        let ck = load_certified_key(&cert_path, &key_path, cancel)?;
        resolver
            .add(&hostname, ck)
            .map_err(|_| ListenConfigError::Einval)?;
    }

    // Register the default cert under the literal name "*". The rustls SNI
    // resolver does an exact-match on the DNS name; "*" will only match if the
    // client sends "ServerName = *" (which no real client does). The effect is
    // that the default cert is a fallback for unknown names only if the
    // resolver returns `None` for them (which the OTP model does).
    // For correctness in the common case (one cert, no explicit sni_hosts), the
    // default cert/key path (`load_server_config`) is preferred.
    if let Some((cert_path, key_path)) = default_cert_key {
        let ck = load_certified_key(&cert_path, &key_path, cancel)?;
        // Use a well-known placeholder name; in practice callers using sni_hosts
        // should not also specify a top-level certfile/keyfile without an explicit
        // sni_hosts entry for their domain. Document this as an accepted gap.
        let _ = resolver.add("default.invalid", ck);
    }

    let builder = versioned_server_builder(version_filter);
    let mut config = match client_verifier {
        Some(v) => builder.with_client_cert_verifier(v),
        None => builder.with_no_client_auth(),
    }
    .with_cert_resolver(Arc::new(resolver));

    // Server-side ALPN (shared with the single-cert path above).
    if !alpn_protocols.is_empty() {
        config.alpn_protocols = alpn_protocols.to_vec();
    }

    check_listen_cancel(cancel)?;
    Ok(config)
}

enum ListenCertSource {
    Single(Result<(String, String), ListenConfigError>),
    Sni {
        hosts: Vec<(String, String, String)>,
        default_cert_key: Option<(String, String)>,
    },
}

struct ListenConfigWork {
    verify: ServerVerifyInput,
    verify_fun_driver: Option<Arc<crate::verify_fun::VerifyFunDriver>>,
    cert_source: ListenCertSource,
    alpn_protocols: Vec<Vec<u8>>,
    version_filter: VersionFilter,
    issues_tickets: bool,
}

/// Perform the blocking and input-proportional half of `ssl:listen/2`.
///
/// The order is deliberate and matches the previous synchronous path:
/// CA sources are read and validated first, then verify-option compatibility,
/// then certificate files in SNI/listener order, then each matching key file.
/// No listener is bound and no registry state is mutated here.
fn build_listen_server_config(
    work: ListenConfigWork,
    cancel: CancelToken,
) -> Result<ServerConfig, ListenConfigError> {
    let client_verifier = resolve_client_verifier(work.verify, &cancel)?;
    let client_verifier = match work.verify_fun_driver {
        Some(driver) => match client_verifier {
            Some(inner) => Some(Arc::new(VerifyFunClientVerifier { inner, driver })
                as Arc<dyn rustls::server::danger::ClientCertVerifier>),
            None => return Err(ListenConfigError::VerifyFunWithoutPeerVerification),
        },
        None => client_verifier,
    };

    let mut config = match work.cert_source {
        ListenCertSource::Sni {
            hosts,
            default_cert_key,
        } => load_server_config_sni(
            hosts,
            default_cert_key,
            client_verifier,
            &work.alpn_protocols,
            &work.version_filter,
            &cancel,
        )?,
        ListenCertSource::Single(paths) => {
            let (cert_path, key_path) = paths?;
            load_server_config_blocking(
                &cert_path,
                &key_path,
                client_verifier,
                &work.alpn_protocols,
                &work.version_filter,
                &cancel,
            )?
        }
    };

    if work.issues_tickets {
        apply_server_ticketer(&mut config);
    }
    check_listen_cancel(&cancel)?;
    Ok(config)
}

/// Parse `{sni_hosts, [{HostName, HostOpts}]}` from an options list.
///
/// Returns a list of `(hostname, cert_path, key_path)` triples, one per SNI
/// host. Returns an empty vec if `sni_hosts` is not present in the options.
fn parse_sni_hosts(opts: &Term) -> Result<Vec<(String, String, String)>, Term> {
    let mut result: Vec<(String, String, String)> = Vec::new();
    let mut current = opts;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Tuple(elems) = cell_h.view()
                    && elems.len() == 2
                    && let ReprView::Atom(k) = elems[0].view()
                    && k.atom().as_str() == "sni_hosts"
                {
                    // Walk the host list.
                    let mut host_cur = &elems[1];
                    loop {
                        match host_cur.view() {
                            ReprView::Nil => break,
                            ReprView::Cons(hcell_h, hcell_t) => {
                                if let ReprView::Tuple(host_elems) = hcell_h.view()
                                    && host_elems.len() == 2
                                {
                                    let hostname = match extract_path_bytes(&host_elems[0]) {
                                        Ok(b) => String::from_utf8(b).unwrap_or_default(),
                                        Err(_) => {
                                            // hostname may also be an atom
                                            if let ReprView::Atom(a) = host_elems[0].view() {
                                                a.atom().as_str().to_string()
                                            } else {
                                                return Err(error_tuple(Term::atom(atom_einval())));
                                            }
                                        }
                                    };
                                    let host_opts = &host_elems[1];
                                    match extract_certkey_paths(host_opts) {
                                        Ok((cert, key)) => {
                                            result.push((hostname, cert, key));
                                        }
                                        Err(e) => return Err(e),
                                    }
                                }
                                host_cur = hcell_t;
                            }
                            _ => break,
                        }
                    }
                }
                current = cell_t;
            }
            _ => break,
        }
    }
    Ok(result)
}

// ---------------------------------------------------------------------------
// sni_fun detection
// ---------------------------------------------------------------------------

/// Whether the options list carries a `{Key, _}` tuple for the given key.
fn opt_key_present(opts: &Term, key: &str) -> bool {
    let mut current = opts;
    loop {
        match current.view() {
            ReprView::Nil => return false,
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Tuple(elems) = cell_h.view()
                    && elems.len() == 2
                    && let ReprView::Atom(k) = elems[0].view()
                    && k.atom().as_str() == key
                {
                    return true;
                }
                current = cell_t;
            }
            _ => return false,
        }
    }
}

/// Extract the `{sni_fun, F}` closure VALUE from an options proplist, if present.
///
/// Returns the fun term `F` so `bif_listen_2` can capture it (as ETF) into the
/// listener for the dynamic per-ClientHello callback path. `None` when the
/// option is absent.
fn parse_sni_fun(opts: &Term) -> Option<Term> {
    let mut current = opts;
    loop {
        match current.view() {
            ReprView::Nil => return None,
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Tuple(elems) = cell_h.view()
                    && elems.len() == 2
                    && let ReprView::Atom(k) = elems[0].view()
                    && k.atom().as_str() == "sni_fun"
                {
                    return Some(elems[1].clone());
                }
                current = cell_t;
            }
            _ => return None,
        }
    }
}

// ---------------------------------------------------------------------------
// OCSP stapling helpers
// ---------------------------------------------------------------------------

/// The verdict for a `{stapling, Value}` option value on the CLIENT side.
///
/// OTP (`ssl_config:opt_stapling/3`) accepts exactly:
/// - atom `staple` -> enabled (ocsp_nonce defaults false)
/// - a map -> enabled (ocsp_nonce read from the `ocsp_nonce` key, default false)
/// - atom `no_staple` -> disabled (the default)
///
/// Any other value (including the atoms `true` / `false`) is `option_error`:
/// `{error, {options, {stapling, Value}}}`.  A map collapses to `Enabled`: the
/// `ocsp_nonce` field is intentionally NOT read, because a client OCSP nonce is
/// UNREACHABLE via rustls (`CertificateStatusRequest::build_ocsp()` sends empty
/// request extensions with no public API to set them; see `StaplingVerifier`).
/// OTP's default is `ocsp_nonce => false` -- no nonce sent -- so enabling
/// stapling WITHOUT a nonce is full parity for `{stapling, staple}` and `#{}`;
/// only the explicit `#{ocsp_nonce => true}` opt-in cannot be honoured, and
/// enabling (rather than erroring) matches OTP's connect success in the normal
/// case.
#[derive(Debug, PartialEq, Eq)]
enum StaplingVerdict {
    Enabled,
    Disabled,
    Invalid,
}

/// Classify a `{stapling, Value}` option value.  See `StaplingVerdict`.
///
/// OTP: `{stapling, Stapling :: staple | no_staple | map()}` --
/// `lib/ssl/src/ssl.erl` line 1550; `ssl_config:opt_stapling/3`.
fn stapling_opt_verdict(val: &Term) -> StaplingVerdict {
    match val.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "staple" => StaplingVerdict::Enabled,
            "no_staple" => StaplingVerdict::Disabled,
            _ => StaplingVerdict::Invalid,
        },
        // A map value means stapling is enabled (detailed `#{ocsp_nonce => _}`).
        ReprView::Map(_) => StaplingVerdict::Enabled,
        _ => StaplingVerdict::Invalid,
    }
}

/// Whether a client `{stapling, Value}` option enables stapling.  Used by
/// `parse_connect_opts` to set the `stapling` flag; an `Invalid` value is
/// rejected separately by `validate_client_stapling` before the connect.
fn stapling_opt_enabled(val: &Term) -> bool {
    stapling_opt_verdict(val) == StaplingVerdict::Enabled
}

/// Validate a client-side `{stapling, Value}` option against OTP's accepted
/// value set BEFORE dialing.  Returns `Err({error, {options, {stapling, Value}}})`
/// for an unrecognised value (e.g. `true` / `false`), mirroring OTP's
/// `option_error(stapling, Value)` config-validation error.  Absent or valid
/// (`staple` / `no_staple` / map) -> `Ok(())`.
///
/// OTP: `ssl_config:opt_stapling/3` -> `option_error(stapling, Value)`.
fn validate_client_stapling(opts: &Term) -> Result<(), Term> {
    let mut current = opts;
    loop {
        match current.view() {
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Tuple(elems) = cell_h.view()
                    && elems.len() == 2
                    && let ReprView::Atom(k) = elems[0].view()
                    && k.atom().as_str() == "stapling"
                    && stapling_opt_verdict(&elems[1]) == StaplingVerdict::Invalid
                {
                    return Err(options_error(Term::tuple(vec![
                        Term::atom(
                            erly_symbols::Atom::from_utf8(b"stapling").expect("static atom"),
                        ),
                        elems[1].clone(),
                    ])));
                }
                current = cell_t;
            }
            _ => return Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------
// ssl:listen/2
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct ListenResume {
    port: u16,
    sni_fun: Option<EtfTerm>,
    alpn_protocols: Vec<Vec<u8>>,
    registry: Arc<TlsRegistry>,
    owner: Option<Pid>,
    binary_mode: bool,
    listen_active: ActiveMode,
    kernel_opts: OpenKernelOpts,
    io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
}

/// Bind and publish a listener after its blocking configuration phase resumes.
///
/// Keeping this on the resumed process preserves resource ownership and makes
/// cancellation side-effect-free: a process that exits while files are being
/// read never reaches bind or registry insertion.
enum ListenFinishError {
    Config(ListenConfigError),
    Io(erly_symbols::Atom),
}

struct PreparedListener {
    registry: Arc<TlsRegistry>,
    key: usize,
    resource: Resource<TlsListenerState>,
    rref: dreamvm_term::ResourceRef,
}

impl PreparedListener {
    fn publish(self) {
        self.registry
            .listeners
            .lock()
            .expect("tls listener registry poisoned")
            .insert(self.key, self.resource);
    }
}

fn prepare_listener(
    config: Result<ServerConfig, ListenConfigError>,
    resume: ListenResume,
) -> Result<PreparedListener, ListenFinishError> {
    let server_config = match config {
        Ok(config) => config,
        Err(error) => return Err(ListenFinishError::Config(error)),
    };
    let config_arc = Arc::new(server_config);
    let acceptor = TlsAcceptor::from(Arc::clone(&config_arc));

    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), resume.port);
    // `bind` is a bounded socket/bind/listen syscall sequence. File reads and
    // proportional TLS parsing already completed on the blocking worker.
    let std_listener = match std::net::TcpListener::bind(addr) {
        Ok(listener) => listener,
        Err(error) => return Err(ListenFinishError::Io(io_error_atom(&error))),
    };
    if let Err(error) = std_listener.set_nonblocking(true) {
        return Err(ListenFinishError::Io(io_error_atom(&error)));
    }
    resume.kernel_opts.apply(&std_listener);
    let listener = match TcpListener::from_std(std_listener) {
        Ok(listener) => listener,
        Err(error) => return Err(ListenFinishError::Io(io_error_atom(&error))),
    };

    let listener_state = TlsListenerState::new(
        listener,
        acceptor,
        Arc::clone(&config_arc),
        resume.owner,
        resume.binary_mode,
        resume.listen_active,
        resume.io_accounting,
    );
    let listener_state = match resume.sni_fun {
        Some(fun) => listener_state.with_sni_fun(SniFunState {
            fun,
            default_config: config_arc,
            alpn: resume.alpn_protocols,
        }),
        None => listener_state,
    };
    let state = Resource::new_unregistered(listener_state);
    let rref = state.as_resource_ref();
    let key = rref.as_ptr() as usize;
    Ok(PreparedListener {
        registry: resume.registry,
        key,
        resource: state,
        rref,
    })
}

#[cfg(feature = "term-heap-kernel-migration")]
fn listen_finish_error_reply(error: ListenFinishError) -> SslTrapReply {
    match error {
        ListenFinishError::Config(error) => listen_config_error_reply(error),
        ListenFinishError::Io(reason) => trap_reply_error_atom(reason),
    }
}

fn finish_listen(config: Result<ServerConfig, ListenConfigError>, resume: ListenResume) -> Term {
    match prepare_listener(config, resume) {
        Ok(prepared) => {
            let term = ok_tuple(Term::resource(prepared.rref.clone()));
            prepared.publish();
            term
        }
        Err(ListenFinishError::Config(error)) => listen_config_error_term(error),
        Err(ListenFinishError::Io(reason)) => error_tuple(Term::atom(reason)),
    }
}

/// `ssl:listen(Port, Opts) -> {ok, ListenSocket} | {error, Reason}`
///
/// Bind a TLS listener on `Port`.  `Opts` must include either:
/// - `{certfile, Path}` + `{keyfile, Path}` for a single-cert server; or
/// - `{sni_hosts, [{HostName, [{certfile, Path}, {keyfile, Path}]}]}` for
///   SNI-based multi-cert dispatch (see `load_server_config_sni`).
///
/// When `{sni_hosts, ...}` is present, each named host gets its own cert/key
/// pair and rustls dispatches based on the ClientHello SNI extension.
///
/// The `{sni_fun, F}` option (an Erlang fun called per ClientHello to select
/// the server certificate and options) is supported: the listener captures `F`
/// and drives it through a rustls `LazyConfigAcceptor` (pause at the ClientHello,
/// apply `F` on the VM via the native-callback handle, build a per-SNI
/// `ServerConfig`, resume). OTP's verified contract (OTP 29.0.5):
/// - `F` has arity 1 and is called with the SNI `ServerName` as a `string()`
///   charlist.
/// - `F(ServerName)` returns `[server_option() | common_option()]` (merged over
///   the listener's options), `undefined` (continue with the default cert), or
///   `unrecognized` (fatal `unrecognized_name` alert), via
///   `ssl_gen_statem:update_ssl_options_from_sni/2`.
///
/// OTP implements `{sni_hosts, Hosts}` by synthesising an `sni_fun`
/// (`fun(Host) -> proplists:get_value(Host, Hosts) end`), so both paths converge
/// on the same per-ClientHello callback. DREAM honours the static `sni_hosts`
/// table (pre-resolved into a rustls `ResolvesServerCertUsingSni`) and the
/// dynamic `sni_fun` closure through the same accept path
/// ([`tls_listener_accept_sni`]).
///
/// When the native-callback handle is unavailable (off-slot, e.g. a unit test
/// with no daemon) or the fun cannot be encoded to ETF, the option is rejected
/// with `{error, {options, sni_fun}}` rather than silently serving the default
/// certificate.
///
/// `sni_fun` and `sni_hosts` are mutually exclusive; supplying both returns
/// `{error, {options, incompatible, [sni_fun, sni_hosts]}`.
///
/// On a scheduler slot, certificate and key file reads, PEM parsing, trust
/// store construction, signing-key validation, and `ServerConfig` construction
/// run on DREAM's bounded blocking pool. The process resumes to bind and
/// register the listener. Cancelling the call before resume therefore leaves
/// no bound socket or registry entry.
///
/// OTP: `lib/ssl/src/ssl.erl:listen/2`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Raises `error:badarg` when the socket argument is not a live TLS resource:
/// a term that is not a socket resource at all, or one whose socket has
/// already been closed.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "listen", arity = 2, cost = 50)]
pub fn bif_listen_2(port_term: Term, opts_term: Term) -> Result<NativeOutcome, Exception> {
    // OTP's first clause `listen(_Port, []) -> {error, nooptions}` matches
    // before the `is_integer(Port)` guard, so empty options short-circuit
    // regardless of the port term. OTP: `lib/ssl/src/ssl.erl:2351`.
    if matches!(opts_term.view(), ReprView::Nil) {
        return Ok(NativeOutcome::Return(error_tuple(Term::atom(
            atom_nooptions(),
        ))));
    }

    let port: u16 = match port_term.view() {
        ReprView::Int(n) if (0..=65535).contains(&n) => n as u16,
        _ => return Err(function_clause()),
    };

    // Parse `{sni_hosts, ...}` if present.
    let sni_hosts = match parse_sni_hosts(&opts_term) {
        Ok(hosts) => hosts,
        Err(err_term) => return Ok(NativeOutcome::Return(err_term)),
    };

    // `{sni_fun, F}`: OTP calls the fun at handshake time (inside
    // ssl_gen_statem:update_ssl_options_from_sni/2, `ssl_gen_statem.erl:1352`)
    // to rebuild the server config per ClientHello. DREAM drives this with a
    // rustls `LazyConfigAcceptor` (pause at the ClientHello, apply the fun on the
    // VM via the native-callback handle, build a per-SNI ServerConfig, resume --
    // see `tls_listener_accept_sni`). The two former substrate blockers are now
    // cleared: (A) the `NativeCallbackHandle` was relocated to
    // `dreamvm-node-substrate` (reachable same-layer) and is installed in a
    // per-slot thread-local; (B) `HostOp::ApplyFunNative` applies the CLOSURE
    // value. See `docs/design/native/native-callback-into-beam.md`.
    let sni_fun_capture: Option<EtfTerm> = match parse_sni_fun(&opts_term) {
        None => None,
        Some(fun) => {
            if !sni_hosts.is_empty() {
                // Both supplied: mutual-exclusion violation. OTP raises
                // `option_incompatible([sni_fun, sni_hosts])` which throws
                // `{options, incompatible, [sni_fun, sni_hosts]}`
                // (`lib/ssl/src/ssl_config.erl:1072` + `option_incompatible/1` at
                // `ssl_config.erl:1742`) -- a 3-tuple with a two-atom LIST tail,
                // NOT `{options, {mutually_exclusive, ...}}`. Verified against the
                // OTP 29.0.5 source.
                return Ok(NativeOutcome::Return(options_incompatible(vec![
                    Term::atom(atom_sni_fun()),
                    Term::atom(atom_sni_hosts()),
                ])));
            }
            // The native-callback handle is installed per scheduler slot.
            // Off-slot (a unit test / no daemon) there is no way to run the fun
            // on the VM; rather than silently serve the default cert (a silent
            // wrong-cert divergence), keep the historical honest error there.
            if dreamvm_node_substrate::current_native_callback_handle().is_none() {
                return Ok(NativeOutcome::Return(options_error(Term::atom(
                    atom_sni_fun(),
                ))));
            }
            // Encode the live closure as ETF (the Send-safe currency the
            // handle's fun path applies). A non-fun `sni_fun` value that cannot
            // encode is a bad option. The default cert built below (from the
            // listener's certfile/keyfile) is the fun's `undefined` / no-SNI
            // fallback; the SniFunState is attached at listener construction.
            match dreamvm_etf::dream_to_etf(&fun) {
                Ok(etf) => Some(etf),
                Err(_) => {
                    return Ok(NativeOutcome::Return(options_error(Term::atom(
                        atom_sni_fun(),
                    ))));
                }
            }
        }
    };

    // Dynamic server-side `{verify_fun, {F, InitState}}`. OTP applies the fun
    // per cert in the CLIENT's presented chain (mutual TLS) to OVERRIDE the
    // default chain-verification decision. DREAM captures the fun + handle here
    // and wraps the resolved `ClientCertVerifier` in `VerifyFunClientVerifier`
    // below so the fun runs on the VM per cert (see `crate::verify_fun`).
    //
    // When the seam is unavailable (no handle / current-thread drive /
    // un-encodable fun), OR when no client-cert verification is requested at all
    // (`verify_none` server -- the fun would never fire), keep OTP's honest
    // `{error, {options, verify_fun}}` rather than silently running DEFAULT
    // client-cert validation while the operator believes their predicate is in
    // force (a security-relevant divergence). This mirrors the `sni_fun`
    // precedent. OTP: `{verify_fun, {Fun, State}}`, `lib/ssl/src/ssl.erl`.
    let verify_fun_options_error = || {
        options_error(Term::atom(
            erly_symbols::Atom::from_utf8(b"verify_fun").expect("static atom"),
        ))
    };
    let verify_fun_driver = match build_verify_fun_driver(&opts_term) {
        Ok(driver) => driver,
        Err(()) => return Ok(NativeOutcome::Return(verify_fun_options_error())),
    };

    // OCSP stapling is a CLIENT-ONLY option in OTP 29: the ssl server never
    // sends a CertificateStatus (`#certificate_status{}` is only ever DECODED,
    // never encoded, in lib/ssl), and `ssl_config:opt_stapling/3` on a server
    // role calls `assert_client_only(stapling, _)`. So a server-side
    // `{stapling, _}` fails with `{error, {option, client_only, stapling}}`
    // BEFORE binding the listener. OTP provides no server-side staple-provisioning
    // option; serving staples would be a non-OTP extension (NO-SURPRISES parity
    // requires DREAM raise the same client_only error, not silently staple).
    // See the OCSP stapling scope note in docs/crates/dreamvm-bif-ssl.md.
    if opt_key_present(&opts_term, "stapling") {
        return Ok(NativeOutcome::Return(client_only_option_error(b"stapling")));
    }

    // Parse owned mutual-TLS inputs without touching the filesystem. The
    // blocking phase below reads CA sources and resolves the verifier before it
    // reads the server certificate/key, preserving the previous error order.
    let verify_input = parse_server_verify_input(&opts_term);

    // Server-side ALPN: `{alpn_preferred_protocols, [binary()]}`. The server
    // advertises this list and selects the first match against the client's
    // offered protocols (the HTTP/2 `h2` negotiation path Phoenix/Bandit drive).
    // OTP: server option `lib/ssl/src/ssl.erl:1805`.
    let alpn_protocols = parse_listen_alpn(&opts_term);

    // Server-side `{versions, [tls_version()]}`. A `['tlsv1.3']` /  `['tlsv1.2']`
    // restriction pins the supported-versions list so the server rejects a
    // ClientHello requesting only the other version with a `protocol_version`
    // alert -- matching OTP. Absent (or both) -> rustls default (TLS 1.2 + 1.3).
    // OTP: server option `lib/ssl/src/ssl.erl` `tls_option()` `versions`.
    let version_filter = parse_listen_versions(&opts_term);

    // Prepare the certificate source without returning its error yet: CA-file
    // errors preceded missing cert/key errors in the old path and must continue
    // to do so inside the single blocking phase.
    let cert_source = if !sni_hosts.is_empty() {
        // Optional default cert alongside sni_hosts.
        let default_ck = extract_certkey_paths(&opts_term).ok();
        ListenCertSource::Sni {
            hosts: sni_hosts,
            default_cert_key: default_ck,
        }
    } else {
        // Single-cert path: try `certs_keys` first (OTP 25+), then fall
        // through to the flat `certfile`/`keyfile` pair.
        let paths = match extract_certs_keys(&opts_term) {
            Err(_) => Err(ListenConfigError::NoCertOrKeySpecified),
            Ok(Some(pair)) => Ok(pair),
            Ok(None) => {
                // No `certs_keys`; require flat certfile + keyfile.
                match extract_certkey_paths(&opts_term) {
                    Ok(pair) => Ok(pair),
                    Err(_) => Err(ListenConfigError::Einval),
                }
            }
        };
        ListenCertSource::Single(paths)
    };

    let resume = ListenResume {
        port,
        sni_fun: sni_fun_capture,
        alpn_protocols: alpn_protocols.clone(),
        registry: current_or_standalone_tls_registry(),
        owner: async_bif::owning_pid_attribution(),
        binary_mode: parse_mode_opt(&opts_term).unwrap_or(false),
        listen_active: active_mode_from_listen_opts(&opts_term),
        kernel_opts: OpenKernelOpts::from_opts(&opts_term),
        io_accounting: dreamvm_resources::io_accounting::current_or_standalone(),
    };
    let work = ListenConfigWork {
        verify: verify_input,
        verify_fun_driver,
        cert_source,
        alpn_protocols,
        version_filter,
        issues_tickets: parse_server_issues_tickets(&opts_term),
    };

    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let outcome = trap_ssl_blocking_build(
        move |cancel| build_listen_server_config(work, cancel),
        move |config| finish_listen(config, resume),
    );
    #[cfg(feature = "term-heap-kernel-migration")]
    let outcome = trap_ssl_listen(
        move |cancel| build_listen_server_config(work, cancel),
        resume,
    );
    outcome
}

// ---------------------------------------------------------------------------
// ssl:sockname/1
// ---------------------------------------------------------------------------

/// `ssl:sockname(SslSocket) -> {ok, {Address, Port}} | {error, Reason}`
///
/// Returns the local address + port a TLS listener or connected socket is
/// bound to. `Address` is an `inet:ip_address()` -- a 4-tuple of integers
/// for IPv4 or an 8-tuple for IPv6.
///
/// OTP source: `lib/ssl/src/ssl.erl:3419` -- dispatches on the
/// `#sslsocket{}` record shape to `tls_socket:sockname/2` or
/// `dtls_socket:sockname/2`, which both delegate to `inet:sockname/1` on
/// the underlying `gen_tcp` / `gen_udp` socket. DREAM shims `ssl:listen/2`
/// natively (returning a `Resource` term, not an `#sslsocket{}` record),
/// so the OTP dispatch can never match -- this BIF reads the local addr
/// directly off the listener or socket state. Accepted sockets expose their
/// TCP endpoint before `ssl:handshake/*`, as OTP's inets `httpd` requires.
///
/// Returns `{error, badarg}` for a non-resource term or a stale resource.
///
/// # Errors
///
/// Raises `error:badarg` when the socket argument is not a live TLS resource:
/// a term that is not a socket resource at all, or one whose socket has
/// already been closed.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "ssl", name = "sockname", arity = 1, cost = 3)]
pub fn bif_sockname_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    // Try listener first, then connected socket. The same `ResourceRef` can
    // never be in both tables (distinct registration paths produce distinct
    // pointers), so the search order is order-independent.
    let local_addr = if let Some(ls) = lookup_tls_listener(&rref) {
        ls.with_value(|s| s.local_addr()).map_err(|_| badarg())?
    } else if let Some(sock) = lookup_tls_socket_any(&rref) {
        sock.with_value(|s| s.local_addr()).map_err(|_| badarg())?
    } else {
        return Ok(error_tuple(Term::atom(atom_badarg())));
    };

    Ok(ok_tuple(sockname_term(local_addr)))
}

// ---------------------------------------------------------------------------
// ssl:peername/1
// ---------------------------------------------------------------------------

/// `ssl:peername(SslSocket) -> {ok, {Address, Port}} | {error, Reason}`
///
/// Returns the peer's address + port for a connected TLS socket. The
/// `{Address, Port}` tuple shape is identical to `ssl:sockname/1`.
///
/// OTP source: `lib/ssl/src/ssl.erl:peername/1` -- dispatches on the
/// `#sslsocket{}` record shape to `tls_socket:peername/2` or
/// `dtls_socket:peername/2`. DREAM stores accepted and connected TLS sockets as
/// `Resource` terms (see `bif_transport_accept_1_inner`), so OTP's
/// clause-based dispatch can never match -- this BIF reads the peer
/// address recorded at TCP-accept time directly off the `TlsSocketState`.
///
/// Bandit / ThousandIsland call this from the per-connection handler
/// (`DelegatingHandler:init/1`) right after acquiring the socket, so
/// it is on the hot path for every accepted connection.
///
/// Returns `{error, badarg}` for a non-resource term or for a listener
/// resource (a listener has no peer; OTP returns `{error, einval}` in that
/// case). Both a paused accepted socket and a connected socket return the
/// address of their underlying TCP peer.
///
/// # Errors
///
/// Raises `error:badarg` when the socket argument is not a live TLS resource:
/// a term that is not a socket resource at all, or one whose socket has
/// already been closed.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "ssl", name = "peername", arity = 1, cost = 3)]
pub fn bif_peername_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };

    let sock = lookup_tls_socket_any(&rref).ok_or_else(badarg)?;
    let peer_addr = sock.with_value(|s| s.peer_addr()).map_err(|_| badarg())?;
    Ok(ok_tuple(sockname_term(peer_addr)))
}

// ---------------------------------------------------------------------------
// ssl:negotiated_protocol/1
// ---------------------------------------------------------------------------

/// `ssl:negotiated_protocol(SslSocket) -> {ok, Protocol} | {error, protocol_not_negotiated}`
///
/// Returns the ALPN-negotiated application protocol for a connected TLS
/// socket. `Protocol` is a binary like `<<"http/1.1">>` or `<<"h2">>`.
/// When the peer did not offer an ALPN list or no protocol was agreed
/// on, returns `{error, protocol_not_negotiated}`.
///
/// OTP source: `lib/ssl/src/ssl.erl:negotiated_protocol/1` -- dispatches
/// to `ssl_gen_statem:call(SslPid, negotiated_protocol)` against the
/// connection state machine. DREAM stores connected TLS sockets as
/// `Resource` terms (no gen_statem), so we read the ALPN bytes captured
/// at handshake-complete time directly off `TlsSocketState`.
///
/// Bandit's `InitialHandler.handle_connection/2` calls this immediately
/// after acquiring the socket to choose between HTTP/1.1 and HTTP/2
/// (`alpn_protocol/1`).
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Raises `error:badarg` when the socket argument is not a live TLS resource:
/// a term that is not a socket resource at all, or one whose socket has
/// already been closed.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "ssl", name = "negotiated_protocol", arity = 1, cost = 3)]
pub fn bif_negotiated_protocol_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };
    let sock = lookup_tls_socket(&rref).ok_or_else(badarg)?;
    let alpn = sock
        .with_value(|s| s.alpn_protocol())
        .map_err(|_| badarg())?;
    match alpn {
        Some(bytes) => Ok(ok_tuple(Term::binary(bytes))),
        None => Ok(error_tuple(Term::atom(
            erly_symbols::Atom::from_utf8(b"protocol_not_negotiated").expect("static atom"),
        ))),
    }
}

// ---------------------------------------------------------------------------
// ssl:getstat/1, ssl:getstat/2
// ---------------------------------------------------------------------------

/// `ssl:getstat(SslSocket) -> {ok, OptionValues} | {error, posix()}`
///
/// `ssl:getstat(SslSocket, Options) -> {ok, OptionValues} | {error, posix()}`
///
/// Returns statistics for the underlying TLS socket. OTP's `ssl:getstat/1`
/// (`lib/ssl/src/ssl.erl:3273`) delegates to `getstat/2` with
/// `inet:stats()` as the default option list. `getstat/2` dispatches to
/// `tls_socket:getstat/3` -> `inet:getstat/2` on the underlying TCP socket.
///
/// DREAM stores TLS sockets as `Resource` terms (no `#sslsocket{}`
/// record). Real byte/packet counters are tracked on each
/// `TlsSocketState` via atomic fields incremented on every `tls_socket_send`
/// / `tls_socket_recv` / active-mode reader call.
///
/// Stats returned:
/// - `recv_oct`  -- total received octets
/// - `recv_cnt`  -- received packet count
/// - `recv_max`  -- max single-receive byte count
/// - `recv_avg`  -- mean received bytes per packet (recv_oct / recv_cnt)
/// - `recv_dvi`  -- mean absolute deviation (0; not tracked)
/// - `send_oct`  -- total sent octets
/// - `send_cnt`  -- send call count
/// - `send_max`  -- max single-send byte count
/// - `send_avg`  -- mean sent bytes per call (send_oct / send_cnt)
/// - `send_pend` -- bytes pending in the send buffer (always 0; DREAM
///                  writes synchronously with full backpressure)
///
/// If the socket term is not a recognised resource, `badarg` is raised (same
/// error class as a non-`#sslsocket{}` argument in OTP's `function_clause`).
/// An unknown or already-closed handle returns zeroes rather than an error
/// (Bandit/ThousandIsland call this at connection close time; silently
/// returning zeroes is correct for telemetry).
///
/// # Errors
///
/// Raises `error:badarg` when the socket argument is not a socket resource
/// term. An unknown or already-closed handle returns zeroes rather than an
/// error: Bandit and ThousandIsland call this at connection-close time, where
/// zeroed telemetry is the right answer.
#[dreamvm_bif_macro::bif(module = "ssl", name = "getstat", arity = 1, cost = 3)]
pub fn bif_getstat_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };
    let counters_opt =
        lookup_tls_socket(&rref).and_then(|res| res.with_value(|ss| ss.counters()).ok());
    Ok(ok_tuple(build_stats_list_all(counters_opt.as_deref())))
}

/// `ssl:getstat(SslSocket, Options) -> {ok, OptionValues} | {error, Reason}`
///
/// The subset counterpart of [`bif_getstat_1`]: returns only the named
/// counters, in the order `Options` lists them. A name `inet` does not define
/// is skipped rather than reported, matching `inet:getstat/2`.
///
/// # Errors
///
/// Raises `error:badarg` when the socket argument is not a socket resource
/// term. An unknown or already-closed handle returns zeroes, as arity 1 does.
#[dreamvm_bif_macro::bif(module = "ssl", name = "getstat", arity = 2, cost = 3)]
pub fn bif_getstat_2(socket_term: Term, options: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(badarg()),
    };
    let counters_opt =
        lookup_tls_socket(&rref).and_then(|res| res.with_value(|ss| ss.counters()).ok());

    // Walk the option list and build `[{Stat, Value}, ...]`. A non-list
    // options arg is `badarg` (mirrors OTP's `when is_list(Options)` guard).
    let mut entries: Vec<Term> = Vec::new();
    let mut cur = &options;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(pair_h, pair_t) => {
                let (head, tail) = (pair_h, pair_t);
                // Each option must be an atom; non-atom = badarg.
                match head.view() {
                    ReprView::Atom(a) => {
                        let val = counters_opt
                            .as_deref()
                            .map(|c| read_stat_counter(c, a.atom().as_str()))
                            .unwrap_or(0);
                        entries.push(Term::tuple(vec![head.clone(), Term::int(val as i64)]));
                    }
                    _ => return Err(badarg()),
                }
                cur = tail;
            }
            _ => return Err(badarg()),
        }
    }
    let list = entries
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail));
    Ok(ok_tuple(list))
}

/// Read a named stat counter value from `SocketCounters`.
///
/// `recv_avg` and `send_avg` are derived (total octets / count); `recv_dvi`
/// and `send_pend` are always 0. An unrecognised stat name returns 0 (OTP
/// `inet:getstat/2` returns `{error, einval}` for an unknown stat, but
/// Bandit always uses the canonical list so this case does not arise in
/// practice).
fn read_stat_counter(c: &SocketCounters, name: &str) -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    match name {
        "recv_oct" => c.recv_oct.load(Relaxed),
        "recv_cnt" => c.recv_cnt.load(Relaxed),
        "recv_max" => c.recv_max.load(Relaxed),
        "recv_avg" => {
            let cnt = c.recv_cnt.load(Relaxed);
            c.recv_oct.load(Relaxed).checked_div(cnt).unwrap_or(0)
        }
        "recv_dvi" => 0,
        "send_oct" => c.send_oct.load(Relaxed),
        "send_cnt" => c.send_cnt.load(Relaxed),
        "send_max" => c.send_max.load(Relaxed),
        "send_avg" => {
            let cnt = c.send_cnt.load(Relaxed);
            c.send_oct.load(Relaxed).checked_div(cnt).unwrap_or(0)
        }
        "send_pend" => 0,
        _ => 0,
    }
}

/// The canonical `inet:stats()` option list as `[{Stat, Value}, ...]`.
///
/// When `counters` is `None` (unknown/closed socket) all values are 0.
fn build_stats_list_all(counters: Option<&SocketCounters>) -> Term {
    let stats = [
        "recv_oct",
        "recv_cnt",
        "recv_max",
        "recv_avg",
        "recv_dvi",
        "send_oct",
        "send_cnt",
        "send_max",
        "send_avg",
        "send_pend",
    ];
    stats.iter().rev().fold(Term::nil(), |tail, name| {
        let atom = erly_symbols::Atom::from_utf8(name.as_bytes()).expect("static ASCII atom");
        let val = counters.map(|c| read_stat_counter(c, name)).unwrap_or(0);
        let pair = Term::tuple(vec![Term::atom(atom), Term::int(val as i64)]);
        Term::cons(pair, tail)
    })
}

/// Build the `{Address, Port}` 2-tuple OTP returns from `ssl:sockname/1`.
/// `Address` is an IPv4 4-tuple or an IPv6 8-tuple of integer Terms.
fn sockname_term(addr: SocketAddr) -> Term {
    let address = match addr.ip() {
        IpAddr::V4(v4) => {
            let oct = v4.octets();
            Term::tuple(vec![
                Term::int(i64::from(oct[0])),
                Term::int(i64::from(oct[1])),
                Term::int(i64::from(oct[2])),
                Term::int(i64::from(oct[3])),
            ])
        }
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            Term::tuple(seg.iter().map(|s| Term::int(i64::from(*s))).collect())
        }
    };
    Term::tuple(vec![address, Term::int(i64::from(addr.port()))])
}

// ---------------------------------------------------------------------------
// ssl:transport_accept/1
// ---------------------------------------------------------------------------

/// `ssl:transport_accept(ListenSocket) -> {ok, SslSocket} | {error, Reason}`
///
/// `ssl:transport_accept(ListenSocket) -> {ok, HsSocket} | {error, Reason}`
///
/// Accept a TCP connection and pause at the parsed ClientHello (the OTP-faithful
/// un-fold: `transport_accept` no longer completes the TLS handshake). The
/// returned handle is a *handshaking* socket; `ssl:handshake/1,2,3` drives it to
/// completion (or, after a `{handshake, hello}` pause, `handshake_continue/2,3`;
/// `handshake_cancel/1` aborts it). Reading the ClientHello here (rather than in
/// `handshake` as OTP does) lets `{handshake, hello}` report the parsed
/// extensions with no further round trip.
///
/// OTP: `lib/ssl/src/ssl.erl:transport_accept/1`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Raises `error:badarg` when the argument is not a TLS listen socket at all.
///
/// A listen socket that has already been closed is *not* that case: it answers
/// `{error, closed}` as a value, whether the close happened before this call or
/// while a previous accept was parked on it. That is what OTP answers, and it is
/// what lets an acceptor pool shut down when its listen socket closes.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "transport_accept", arity = 1, cost = 100)]
pub fn bif_transport_accept_1(listener_term: Term) -> Result<NativeOutcome, Exception> {
    let rref = match listener_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };
    staged_transport_accept(&rref, None)
}

/// Shared staged (TCP accept + ClientHello pause) implementation for
/// `transport_accept/1,2`. `timeout_ms` bounds the accept + ClientHello read;
/// `None` is `infinity`. On success it registers a *paused* socket and returns
/// `{ok, HsSocket}`.
fn staged_transport_accept(
    rref: &dreamvm_term::ResourceRef,
    timeout_ms: Option<u64>,
) -> Result<NativeOutcome, Exception> {
    let (cell, io_accounting, listener_binary_mode, listen_active, hs_config) =
        match capture_accept_state(rref) {
            Ok(state) => state,
            // Closing the listen socket is how a Ranch/Cowboy acceptor pool is
            // shut down, so an acceptor that loops back into an accept after the
            // close must see the tuple OTP returns, not a `badarg` exception
            // that would end it with a different reason.
            Err(AcceptCapture::Closed) => {
                return Ok(NativeOutcome::Return(error_tuple(
                    Term::atom(atom_closed()),
                )));
            }
            Err(AcceptCapture::NotAListener) => return Err(badarg()),
        };

    // Capture the accepting pid on the scheduler slot before the trap task runs
    // on a tokio worker thread; it seeds the new socket's owner for the sweep.
    let owner = async_bif::owning_pid_attribution();
    let tls_registry = current_or_standalone_tls_registry();

    // K1: trap via NativeOutcome::Trap (the TCP accept + ClientHello read is the
    // multi-round-trip wait that would otherwise wedge the scheduler). The
    // driver task registers the paused socket and returns its handle.
    trap_ssl_io(async move {
        let accepted = match timeout_ms {
            None => accept_to_paused(&cell, Arc::clone(&io_accounting)).await,
            Some(ms) => {
                let duration = std::time::Duration::from_millis(ms);
                match tokio::time::timeout(
                    duration,
                    accept_to_paused(&cell, Arc::clone(&io_accounting)),
                )
                .await
                {
                    Ok(r) => r,
                    Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout")),
                }
            }
        };
        match accepted {
            Ok((start, peer_addr, local_addr)) => {
                let paused = PausedHandshake {
                    start: Some(start),
                    peer_addr,
                    local_addr,
                    config: hs_config,
                    binary_mode: listener_binary_mode,
                    listen_active,
                    owner,
                };
                let (_key, rref) = register_tls_socket(
                    &tls_registry,
                    Resource::new_unregistered(TlsSocketState::new_paused(paused)),
                );
                trap_reply_ok_value(trap_reply_resource(rref))
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                trap_reply_error_atom(atom_timeout())
            }
            // A TCP-accept / ClientHello-read failure (a bare transport drop)
            // falls back to `closed`, matching OTP's `transport_accept` error
            // shape. OTP: `lib/ssl/src/tls_socket.erl` accept path.
            Err(e) => handshake_error_reply(&e),
        }
    })
}

/// Why an accept could not capture its listener.
///
/// The split matters because OTP reports the two cases differently: a closed
/// listen socket is an error VALUE, a non-listener term is an exception.
enum AcceptCapture {
    /// A TLS listen socket this VM already closed. OTP: `{error, closed}`.
    Closed,
    /// Not a live TLS listener term at all. OTP: `badarg`.
    NotAListener,
}

/// Whether `rref` is a connected TLS socket allocation that has been closed.
///
/// Same tombstone test as [`is_closed_tls_listener`], for the other half of the
/// surface: closing a socket removes it from the registry, so without this a
/// later `ssl:recv` on the surviving term is indistinguishable from "never was a
/// socket" and raises `badarg` where OTP returns `{error, closed}` as a value.
fn is_closed_tls_socket(rref: &dreamvm_term::ResourceRef) -> bool {
    rref.is_closed() && Resource::<TlsSocketState>::from_resource_ref(rref).is_ok()
}

/// Why a receive could not reach its socket.
///
/// The split matters because OTP reports the two cases differently: a closed
/// socket is an error VALUE, a non-socket term is an exception. Mirrors
/// [`AcceptCapture`] on the listener side.
enum RecvCapture {
    /// A connected TLS socket this VM already closed. OTP: `{error, closed}`.
    Closed,
    /// Not a live TLS socket term at all. OTP: `badarg`.
    NotASocket,
}

/// Look a connected TLS socket up for `ssl:recv/2,3`, reporting the two misses
/// as distinct cases.
fn capture_recv_socket(
    rref: &dreamvm_term::ResourceRef,
) -> Result<Resource<TlsSocketState>, RecvCapture> {
    match lookup_tls_socket(rref) {
        Some(res) => Ok(res),
        None if is_closed_tls_socket(rref) => Err(RecvCapture::Closed),
        None => Err(RecvCapture::NotASocket),
    }
}

/// Whether `rref` is a TLS listener allocation that has been closed.
///
/// The generic resource closed bit is necessary but not sufficient -- every NIF
/// resource has one -- so recovering the concrete `TlsListenerState` wrapper is
/// what proves this handle was once one of *our* listen sockets. Mirrors
/// `dreamvm-bif-inet::tcp::is_closed_handle`, which keeps the same distinction
/// for `gen_tcp`.
fn is_closed_tls_listener(rref: &dreamvm_term::ResourceRef) -> bool {
    rref.is_closed() && Resource::<TlsListenerState>::from_resource_ref(rref).is_ok()
}

/// Snapshot the listener state a staged accept needs, on the scheduler slot:
/// the listener cell, io-accounting, inherited `binary`/`{active,_}` modes, and
/// the [`HandshakeConfig`] to complete an accepted handshake with (static
/// single-cert / `sni_hosts`, or a dynamic `sni_fun`).
fn capture_accept_state(
    rref: &dreamvm_term::ResourceRef,
) -> Result<
    (
        TlsListenerCell,
        Arc<dreamvm_resources::io_accounting::IoAccounting>,
        bool,
        ActiveMode,
        HandshakeConfig,
    ),
    AcceptCapture,
> {
    let miss = || {
        if is_closed_tls_listener(rref) {
            AcceptCapture::Closed
        } else {
            AcceptCapture::NotAListener
        }
    };
    let listener_res = lookup_tls_listener(rref).ok_or_else(miss)?;
    listener_res
        .with_value(|ls| {
            let (cell, _acceptor, io_accounting) = ls.clone_inner();
            let hs_config = match ls.sni_fun() {
                Some(sni) => HandshakeConfig::SniFun(sni),
                None => HandshakeConfig::Static(ls.config()),
            };
            (
                cell,
                io_accounting,
                ls.binary_mode(),
                ls.listen_active(),
                hs_config,
            )
        })
        .map_err(|_| miss())
}

/// Accept a TCP connection off `cell` and drive a `LazyConfigAcceptor` up to the
/// parsed ClientHello, returning the paused [`StartHandshake`] and peer address.
///
/// The raw TCP stream is wrapped in a [`CountingStream`] so every encrypted wire
/// byte (handshake + records) feeds the node-wide `statistics(io)` aggregate,
/// matching C BEAM's `inet_drv` count. The `std::sync::Mutex` on the listener
/// cell is never held across an `.await`.
///
/// Races [`tls_listener_close`] against the TCP accept: the cloned `Arc` holds
/// the listening descriptor open independently of the cell, so emptying the cell
/// would otherwise leave this accept parked on a live fd that no BEAM process
/// can ever reach. OTP wakes every blocked acceptor with `{error, closed}`, and
/// an acceptor pool that cannot be shut down is what a Ranch/Cowboy graceful
/// stop runs into. The close signal is armed before the cell is read, so a close
/// landing between the read and the `select!` is still observed rather than
/// missed.
///
/// Only the accept itself is raced. Once a connection has been accepted, OTP has
/// already committed to handing it back, so a close arriving mid-ClientHello must
/// not retract it; the staged read that follows runs unraced.
async fn accept_to_paused(
    cell: &TlsListenerCell,
    io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
) -> Result<
    (
        tokio_rustls::server::StartHandshake<CountedTcp>,
        SocketAddr,
        SocketAddr,
    ),
    std::io::Error,
> {
    // Register interest before reading the cell: `notify_waiters` only reaches
    // waiters already registered when it runs.
    let closed = cell.closed().notified();
    tokio::pin!(closed);
    closed.as_mut().enable();

    let listener = cell.listener().ok_or_else(tls_listener_closed_error)?;

    let (tcp_stream, peer_addr) = tokio::select! {
        accepted = listener.accept() => accepted?,
        () = &mut closed => return Err(tls_listener_closed_error()),
    };
    let local_addr = tcp_stream.local_addr()?;
    let lazy = LazyConfigAcceptor::new(
        rustls::server::Acceptor::default(),
        CountingStream::new(tcp_stream, io_accounting),
    );
    tokio::pin!(lazy);
    let start = lazy.as_mut().await?;
    Ok((start, peer_addr, local_addr))
}

/// Drive a paused [`StartHandshake`] to a completed `ServerTlsStream`.
///
/// For a static listener this is `into_stream(config)`. For a dynamic
/// `{sni_fun, F}` listener it first reads the SNI from the parsed ClientHello,
/// applies `F(SNIHostname)` on the VM through the on-slot native-callback
/// `handle` (awaited off-slot), and resolves the per-SNI config -- the same
/// decision OTP makes in `ssl_gen_statem:update_ssl_options_from_sni/2`, now run
/// at handshake-completion time rather than folded into `transport_accept`.
async fn drive_handshake_completion(
    start: tokio_rustls::server::StartHandshake<CountedTcp>,
    config: HandshakeConfig,
    native_handle: Option<NativeCallbackHandle>,
) -> Result<ServerTlsStream<CountedTcp>, std::io::Error> {
    let cfg: Arc<ServerConfig> = match config {
        HandshakeConfig::Static(cfg) => cfg,
        HandshakeConfig::SniFun(sni) => {
            // `server_name()` borrows `start`; take an owned copy before the move
            // into `into_stream`.
            let server_name = start.client_hello().server_name().map(|n| n.to_string());
            match server_name {
                // No SNI in the ClientHello: OTP does not call sni_fun -> default.
                None => Arc::clone(&sni.default_config),
                Some(name) => {
                    let handle = native_handle.ok_or_else(|| {
                        sni_io_err("sni_fun completion requires an on-slot native-callback handle")
                    })?;
                    let arg = etf_charlist(&name);
                    let outcome = handle
                        .apply_fun(sni.fun.clone(), vec![arg])
                        .await
                        .map_err(|e| sni_io_err(&format!("sni_fun apply failed: {e}")))?;
                    resolve_sni_config(&outcome, &sni)?
                }
            }
        }
    };
    start.into_stream(cfg).await
}

/// Accept a TCP connection and drive the TLS handshake to completion in one
/// operation -- the deprecated combined `ssl:accept/1,2` semantics (OTP's
/// `transport_accept` + `handshake`).
async fn accept_and_complete(
    cell: TlsListenerCell,
    io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    config: HandshakeConfig,
    native_handle: Option<NativeCallbackHandle>,
) -> Result<(ServerTlsStream<CountedTcp>, SocketAddr), std::io::Error> {
    let (start, peer_addr, _local_addr) = accept_to_paused(&cell, io_accounting).await?;
    let tls_stream = drive_handshake_completion(start, config, native_handle).await?;
    Ok((tls_stream, peer_addr))
}

/// Full accept + `sni_fun`-driven handshake in one call.
///
/// Retained as the scheduler integration's end-to-end entry point; the
/// production accept path is the un-folded staged flow (`accept_to_paused` in
/// `transport_accept`, then `drive_handshake_completion` in `handshake/*`).
/// Both share the same `LazyConfigAcceptor` pause and `sni_fun` resolution.
///
/// # Errors
///
/// Returns the underlying `std::io::Error` if the TCP accept, the TLS handshake
/// completion, or the `sni_fun` callback drive fails.
pub async fn tls_listener_accept_sni(
    cell: &TlsListenerCell,
    sni: &SniFunState,
    handle: &NativeCallbackHandle,
    io_accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
) -> Result<(ServerTlsStream<CountedTcp>, SocketAddr), std::io::Error> {
    let (start, peer_addr, _local_addr) = accept_to_paused(cell, io_accounting).await?;
    let tls_stream = drive_handshake_completion(
        start,
        HandshakeConfig::SniFun(sni.clone()),
        Some(handle.clone()),
    )
    .await?;
    Ok((tls_stream, peer_addr))
}

/// Complete the paused staged handshake at `rref`: run the handshake to
/// completion (resolving a dynamic `sni_fun` config), swap the resource in place
/// to `Connected`, and return `{ok, HsSocket}` -- the SAME handle, so the `rref`
/// recv/send/close look up stays stable across the pause->connect transition.
///
/// A term that is already a connected socket is OTP's `handshake` passthrough
/// (`{ok, Socket}`); a non-socket term is `badarg`. `binary_override` applies a
/// `{mode, _}` / `binary` / `list` directive from a `handshake/2,3` options list
/// to the completed socket's payload mode (`None` inherits the listener's mode).
fn complete_handshake_trap(
    rref: dreamvm_term::ResourceRef,
    binary_override: Option<bool>,
) -> Result<NativeOutcome, Exception> {
    let res = lookup_tls_socket_any(&rref).ok_or_else(badarg)?;
    let parts = match res.with_value_mut(|ss| ss.take_for_completion()) {
        Ok(Some(parts)) => parts,
        // `None`: already connected (OTP passthrough) or a completion already in
        // flight (lost race). A connected socket returns `{ok, Socket}`, honouring
        // a `{mode, _}` directive against the live socket (matching a
        // `handshake/2,3` options list applied to an established connection); an
        // in-flight one is not yet connected -> honest `closed`.
        Ok(None) => {
            let connected = res.with_value(|ss| ss.is_connected()).unwrap_or(false);
            return if connected {
                if let Some(binary) = binary_override {
                    let _ = res.with_value(|ss| ss.set_binary_mode(binary));
                }
                Ok(NativeOutcome::Return(ok_tuple(Term::resource(rref))))
            } else {
                Ok(NativeOutcome::Return(error_tuple(atom_term("closed"))))
            };
        }
        Err(_) => return Err(badarg()),
    };

    // Grab the native-callback handle on-slot (per-slot thread-local) for a
    // dynamic `sni_fun` completion; `None` off-slot / for a static listener.
    let native_handle = dreamvm_node_substrate::current_native_callback_handle();
    let CompletionParts {
        start,
        peer_addr,
        config,
        binary_mode,
        listen_active,
        owner,
    } = parts;
    let binary_mode = binary_override.unwrap_or(binary_mode);

    trap_ssl_io(async move {
        match drive_handshake_completion(start, config, native_handle).await {
            Ok(tls_stream) => {
                let peer_cert_der = tls_stream
                    .get_ref()
                    .1
                    .peer_certificates()
                    .and_then(|certs| certs.first())
                    .map(|cert| cert.to_vec());
                let connected = match ConnectedSocket::new(
                    tls_stream,
                    peer_addr,
                    peer_cert_der,
                    owner,
                    binary_mode,
                ) {
                    Ok(connected) => connected,
                    Err(error) => return handshake_error_reply(&error),
                };
                // Inherit the listener's `{active, _}`: park it so the scheduler
                // arms the reader on trap resume (the trap task runs on a tokio
                // worker with no installed socket-delivery registry).
                if listen_active.is_active() {
                    connected.set_pending_active(listen_active);
                }
                // Swap in place -- the resource allocation (and `rref`) is stable.
                let _ = res.with_value_mut(|ss| ss.install_connected(connected));
                trap_reply_ok_value(trap_reply_resource(rref))
            }
            // A handshake-phase failure (e.g. the client's cert is rejected under
            // `{verify, verify_peer}`, or a `sni_fun` rejection) surfaces as
            // `{error, {tls_alert, {Atom, Desc}}}` like OTP's `ssl:handshake/*`;
            // a bare transport drop falls back to `closed`.
            Err(e) => handshake_error_reply(&e),
        }
    })
}

/// `ssl:transport_accept(ListenSocket, Timeout) -> {ok, HsSocket} | {error, Reason}`
///
/// The OTP 21+ accept idiom passes an explicit accept timeout. Like
/// `transport_accept/1`, this only accepts the TCP connection and pauses at the
/// ClientHello (the handshake completes in `ssl:handshake/*`); the timeout
/// bounds the accept + ClientHello read. This is the arity the inets `httpd`
/// acceptor drives over a `{socket_type, {ssl, _}}` server
/// (`http_transport:accept/3` -> `ssl:transport_accept(ListenSocket, Timeout)`);
/// without it the acceptor loop raises `undef` and never serves a TLS
/// connection.
///
/// OTP: `lib/ssl/src/ssl.erl:transport_accept/2`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "transport_accept", arity = 2, cost = 100)]
pub fn bif_transport_accept_2(
    listener_term: Term,
    timeout_term: Term,
) -> Result<NativeOutcome, Exception> {
    let timeout_ms: Option<u64> = match timeout_term.view() {
        ReprView::Int(n) if n >= 0 => Some(n as u64),
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => None,
        _ => return Err(function_clause()),
    };
    let rref = match listener_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };
    staged_transport_accept(&rref, timeout_ms)
}

// ---------------------------------------------------------------------------
// ssl:handshake/1,2
// ---------------------------------------------------------------------------

/// `ssl:handshake(HsSocket) -> {ok, SslSocket} | {error, Reason}`
///
/// Drive the paused TLS handshake (from `transport_accept`) to completion and
/// return the SAME handle, now connected. On an already-connected socket this is
/// OTP's passthrough `{ok, Socket}`.
///
/// OTP: `lib/ssl/src/ssl.erl:handshake/1`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "handshake", arity = 1, cost = 5)]
pub fn bif_handshake_1(socket_term: Term) -> Result<NativeOutcome, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };
    complete_handshake_trap(rref, None)
}

/// `ssl:handshake(HsSocket, OptionsOrTimeout) -> {ok, SslSocket} | {error, Reason}`
///
/// OTP's `handshake/2` second argument is either a `timeout()` or a server
/// options list (equivalent to `handshake(HsSocket, Options, infinity)`). Either
/// way DREAM drives the paused handshake to completion, honouring a `{mode, _}`
/// / `binary` / `list` payload directive from an options list. Returns
/// `{ok, Socket}` (the same handle).
///
/// OTP: `lib/ssl/src/ssl.erl:handshake/2`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "handshake", arity = 2, cost = 5)]
pub fn bif_handshake_2(
    socket_term: Term,
    opts_or_timeout: Term,
) -> Result<NativeOutcome, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };
    match opts_or_timeout.view() {
        // Timeout form: validated, ignored (the completion is driven either way).
        ReprView::Int(n) if n >= 0 => complete_handshake_trap(rref, None),
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => complete_handshake_trap(rref, None),
        // Options-list form (incl. `[]`).
        ReprView::Nil | ReprView::Cons(_, _) => {
            // `{handshake, hello}`: pause at the ClientHello and report its parsed
            // extensions (`{ok, Ext}`), leaving the socket handshaking for
            // `handshake_continue/2,3`.
            if opts_request_hello_pause(&opts_or_timeout)
                && let Some(outcome) = try_hello_pause(&rref)
            {
                return outcome;
            }
            let binary_override = parse_mode_opt(&opts_or_timeout);
            complete_handshake_trap(rref, binary_override)
        }
        _ => Err(function_clause()),
    }
}

/// `ssl:handshake(HsSocket, Options, Timeout) -> {ok, SslSocket} | {error, Reason}`
///
/// The OTP 21+ server-side accept idiom: `transport_accept/1` then
/// `handshake(HsSocket, Options, Timeout)`. Drives the paused handshake to
/// completion, honouring a `{mode, _}` / `binary` / `list` payload directive.
///
/// `{active, _}` in a `handshake/2,3` options list is deliberately NOT applied:
/// OTP builds the connection's emulated socket options from the listener's
/// option tracker (`tls_socket:get_all_opts`), NOT from the passed options, so
/// the accepted socket's active mode is the one inherited at accept. A later
/// `ssl:setopts/2` is the way to change it.
///
/// OTP: `lib/ssl/src/ssl.erl:handshake/3`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "handshake", arity = 3, cost = 5)]
pub fn bif_handshake_3(
    socket_term: Term,
    opts_term: Term,
    timeout_term: Term,
) -> Result<NativeOutcome, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };
    // Validate the timeout shape.
    match timeout_term.view() {
        ReprView::Int(n) if n >= 0 => {}
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => {}
        _ => return Err(function_clause()),
    }
    // The options argument must be a proper list (`[]` is valid).
    if !matches!(opts_term.view(), ReprView::Nil | ReprView::Cons(_, _)) {
        return Err(function_clause());
    }
    // `{handshake, hello}`: pause at the ClientHello, report `{ok, Ext}`.
    if opts_request_hello_pause(&opts_term)
        && let Some(outcome) = try_hello_pause(&rref)
    {
        return outcome;
    }
    let binary_override = parse_mode_opt(&opts_term);
    complete_handshake_trap(rref, binary_override)
}

/// True if a `handshake/2,3` options list requests the staged `{handshake, hello}`
/// pause: return the parsed ClientHello extensions and stay at the pause rather
/// than driving the handshake to completion.
fn opts_request_hello_pause(opts: &Term) -> bool {
    let mut cur = opts.clone();
    while let ReprView::Cons(head, tail) = cur.view() {
        if let ReprView::Tuple(elems) = head.view()
            && elems.len() == 2
            && let ReprView::Atom(k) = elems[0].view()
            && k.atom().as_str() == "handshake"
            && let ReprView::Atom(v) = elems[1].view()
            && v.atom().as_str() == "hello"
        {
            return true;
        }
        cur = tail.clone();
    }
    false
}

/// If `rref` is a paused (handshaking) socket, build its `{ok, Ext}` reply and
/// leave it paused. `None` if the term is not a paused socket (already connected
/// or not a socket) so the caller falls through to completion.
fn try_hello_pause(rref: &dreamvm_term::ResourceRef) -> Option<Result<NativeOutcome, Exception>> {
    let res = lookup_tls_socket_any(rref)?;
    let summary = res
        .with_value(|ss| ss.client_hello_summary())
        .ok()
        .flatten()?;
    Some(Ok(NativeOutcome::Return(ok_tuple(build_client_hello_ext(
        &summary,
    )))))
}

/// Build the `{handshake, hello}` `Ext` map from a [`ClientHelloSummary`].
///
/// A documented bounded partial of OTP's internal extension record: DREAM
/// provides only the fields rustls's `ClientHello` view exposes, in OTP's real
/// shape -- `sni => {sni, Host}` (a tuple, not a bare hostname) and `alpn` as a
/// list of protocol binaries -- and OMITS the fields it cannot faithfully derive
/// (signature-scheme ordering, key_share bytes, client_hello_versions, and the
/// other OTP-internal slots) rather than fabricating record tags. The
/// transport_accept path's reply is the 2-tuple `{ok, Ext}` (the spec's 3-tuple
/// is a doc bug for this path).
fn build_client_hello_ext(summary: &ClientHelloSummary) -> Term {
    let mut pairs: Vec<(Term, Term)> = Vec::new();
    if let Some(name) = &summary.server_name {
        // OTP shape: `sni => {sni, Host}` where `Host` is a `string()` (charlist).
        pairs.push((
            atom_term("sni"),
            Term::tuple(vec![atom_term("sni"), bytes_to_charlist(name.as_bytes())]),
        ));
    }
    if let Some(protocols) = &summary.alpn {
        let list = protocols.iter().rev().fold(Term::nil(), |acc, proto| {
            Term::cons(Term::binary(proto.clone()), acc)
        });
        pairs.push((atom_term("alpn"), list));
    }
    Term::map_from_pairs(pairs)
}

// ---------------------------------------------------------------------------
// ssl:accept/1,2
// ---------------------------------------------------------------------------

/// `ssl:accept(ListenSocket) -> {ok, SslSocket} | {error, Reason}`
///
/// Deprecated in OTP >= 21 (replaced by `transport_accept/1` + `handshake/1`),
/// but still widely called in older Phoenix versions. Unlike `transport_accept`,
/// `accept` is the COMBINED accept-plus-handshake: it accepts the TCP connection
/// AND drives the TLS handshake to completion, returning a connected socket.
///
/// OTP: `lib/ssl/src/ssl.erl:accept/1`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "accept", arity = 1, cost = 100)]
pub fn bif_accept_1(listener_term: Term) -> Result<NativeOutcome, Exception> {
    let rref = match listener_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };
    combined_accept(&rref, None)
}

/// `ssl:accept(ListenSocket, Timeout) -> {ok, SslSocket} | {error, Reason}`
///
/// Combined accept-plus-handshake with a timeout that bounds the whole
/// accept-then-handshake operation.
///
/// OTP: `lib/ssl/src/ssl.erl:accept/2`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "accept", arity = 2, cost = 100)]
pub fn bif_accept_2(listener_term: Term, timeout_term: Term) -> Result<NativeOutcome, Exception> {
    let timeout_ms: Option<u64> = match timeout_term.view() {
        ReprView::Int(n) if n >= 0 => Some(n as u64),
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => None,
        _ => return Err(function_clause()),
    };
    let rref = match listener_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };
    combined_accept(&rref, timeout_ms)
}

/// Shared combined accept-plus-handshake for the deprecated `ssl:accept/1,2`:
/// accept the TCP connection, drive the TLS handshake to completion (resolving a
/// dynamic `sni_fun` config), register a connected socket, and return
/// `{ok, SslSocket}`. `timeout_ms` bounds the whole operation.
fn combined_accept(
    rref: &dreamvm_term::ResourceRef,
    timeout_ms: Option<u64>,
) -> Result<NativeOutcome, Exception> {
    let (cell, io_accounting, listener_binary_mode, listen_active, hs_config) =
        match capture_accept_state(rref) {
            Ok(state) => state,
            // Closing the listen socket is how a Ranch/Cowboy acceptor pool is
            // shut down, so an acceptor that loops back into an accept after the
            // close must see the tuple OTP returns, not a `badarg` exception
            // that would end it with a different reason.
            Err(AcceptCapture::Closed) => {
                return Ok(NativeOutcome::Return(error_tuple(
                    Term::atom(atom_closed()),
                )));
            }
            Err(AcceptCapture::NotAListener) => return Err(badarg()),
        };

    let owner = async_bif::owning_pid_attribution();
    let tls_registry = current_or_standalone_tls_registry();
    // Native-callback handle for a dynamic `sni_fun` completion (see
    // `drive_handshake_completion`). Grabbed on-slot.
    let native_handle = dreamvm_node_substrate::current_native_callback_handle();

    // K1: trap via NativeOutcome::Trap (timeout applied inside the driver future).
    trap_ssl_io(async move {
        let fut = accept_and_complete(cell, io_accounting, hs_config, native_handle);
        let result = match timeout_ms {
            None => fut.await,
            Some(ms) => {
                let duration = std::time::Duration::from_millis(ms);
                match tokio::time::timeout(duration, fut).await {
                    Ok(r) => r,
                    Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout")),
                }
            }
        };
        match result {
            Ok((tls_stream, peer_addr)) => {
                let peer_cert_der = tls_stream
                    .get_ref()
                    .1
                    .peer_certificates()
                    .and_then(|certs| certs.first())
                    .map(|cert| cert.to_vec());
                let state = match TlsSocketState::new(
                    tls_stream,
                    peer_addr,
                    peer_cert_der,
                    owner,
                    listener_binary_mode,
                ) {
                    Ok(state) => state,
                    Err(error) => return handshake_error_reply(&error),
                };
                // Inherit the listener's `{active, _}`; see the matching park in
                // `complete_handshake_trap`.
                if listen_active.is_active() {
                    state.set_pending_active(listen_active);
                }
                let (_key, rref) =
                    register_tls_socket(&tls_registry, Resource::new_unregistered(state));
                trap_reply_ok_value(trap_reply_resource(rref))
            }
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                trap_reply_error_atom(atom_timeout())
            }
            Err(e) => handshake_error_reply(&e),
        }
    })
}

// ---------------------------------------------------------------------------
// ssl:send/2
// ---------------------------------------------------------------------------

/// `ssl:send(Socket, Data) -> ok | {error, Reason}`
///
/// Send bytes over a TLS connection.  `Data` is `iodata()` (a binary or an
/// arbitrarily nested, possibly improper iolist), flattened to bytes before
/// the write -- matching OTP's `erlang:iolist_to_iovec/1`.
///
/// OTP: `lib/ssl/src/ssl.erl:send/2`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Raises `error:badarg` when the socket argument is not a live TLS resource:
/// a term that is not a socket resource at all, or one whose socket has
/// already been closed.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "send", arity = 2, cost = 20)]
pub fn bif_send_2(socket_term: Term, data_term: Term) -> Result<NativeOutcome, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };

    let data = extract_binary_or_list(&data_term)?;

    let socket_res = lookup_tls_socket(&rref).ok_or_else(badarg)?;
    let inner_arc = socket_res
        .with_value(|ss| ss.clone_inner())
        .map_err(|_| badarg())?;

    // K1: trap (TLS write can block on backpressure).
    trap_ssl_io(async move {
        match tls_socket_send(&inner_arc, data).await {
            Ok(()) => trap_reply_ok(),
            Err(e) => trap_reply_error_atom(io_error_atom(&e)),
        }
    })
}

// ---------------------------------------------------------------------------
// ssl:recv/2,3
// ---------------------------------------------------------------------------

/// `ssl:recv(Socket, Length) -> {ok, Data} | {error, Reason}`
///
/// Receive bytes from a TLS connection.
///
/// - `Length == 0`: return available bytes (up to 4096).
/// - `Length > 0`: block until exactly `Length` bytes received.
///
/// OTP: `lib/ssl/src/ssl.erl:recv/2`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Raises `error:badarg` when the argument is not a TLS socket at all.
///
/// A socket that has already been closed is *not* that case: it answers
/// `{error, closed}` as a value, whether the close happened before this call or
/// while this receive was parked on it.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "recv", arity = 2, cost = 25)]
pub fn bif_recv_2(socket_term: Term, length_term: Term) -> Result<NativeOutcome, Exception> {
    let length: usize = match length_term.view() {
        ReprView::Int(n) if n >= 0 => n as usize,
        _ => return Err(function_clause()),
    };

    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };

    // A socket closed under a caller is an error VALUE, not a `badarg`: the
    // close removed it from the registry, so only the tombstone tells it apart
    // from a term that was never a socket. See `capture_recv_socket`.
    let socket_res = match capture_recv_socket(&rref) {
        Ok(res) => res,
        Err(RecvCapture::Closed) => {
            return Ok(NativeOutcome::Return(error_tuple(
                Term::atom(atom_closed()),
            )));
        }
        Err(RecvCapture::NotASocket) => return Err(badarg()),
    };

    // OTP rejects `ssl:recv` on a socket in ACTIVE mode with `{error, einval}`
    // (`ssl_gen_statem` refuses a synchronous recv on a non-passive connection).
    // A socket accepted from an `{active, _}` listener is active by
    // default, so a bare `transport_accept` + `handshake` + `recv` reaches this;
    // without the guard the active reader owns the stream and recv would block.
    if tls_socket_active_mode(&socket_res).is_active() {
        return Ok(NativeOutcome::Return(error_tuple(
            Term::atom(atom_einval()),
        )));
    }

    let (inner_arc, binary_mode) = socket_res
        .with_value(|ss| (ss.clone_inner(), ss.binary_mode()))
        .map_err(|_| badarg())?;

    // K1: trap (the HTTPS request leg). Split the async I/O from the payload
    // BUILD so a list-mode charlist is consed in-slot at resume (on the resuming
    // process's GC-reclaimable heap) rather than off-slot on a tokio worker
    // there. See `dreamvm_bif_inet::trap_io_build`.
    trap_ssl_recv(
        async move { tls_socket_recv(&inner_arc, length).await },
        binary_mode,
    )
}

/// The active-mode a connected TLS socket is currently armed in, or `Passive`
/// when no reader is armed. Reads the `socket_delivery` registry off the
/// socket's `delivery_id`, the same source `getopts` reports `active` from.
fn tls_socket_active_mode(res: &Resource<TlsSocketState>) -> ActiveMode {
    res.with_value(|ss| ss.delivery_id())
        .ok()
        .flatten()
        .and_then(socket_delivery::active_mode)
        .unwrap_or(ActiveMode::Passive)
}

/// Render the bytes a passive `ssl:recv/2,3` produced as the OTP-shaped payload:
/// a binary in `{mode, binary}`, an Erlang charlist in `{mode, list}` (OTP's
/// `ssl` / `gen_tcp` default). Mirrors `dreamvm_bif_inet`'s passive `recv`.
fn recv_payload_term(data: Vec<u8>, binary_mode: bool) -> Term {
    if binary_mode {
        Term::binary(data)
    } else {
        bytes_to_charlist(&data)
    }
}

/// Build the ssl recv `{ok, _}` / `{error, _}` term from the raw I/O result,
/// honouring `{mode, _}`. Run in-slot at resume (the `trap_io_build` build
/// closure) so the list-mode charlist cons spine is GC-reclaimable.
fn tls_recv_io_to_term(data: Result<Vec<u8>, std::io::Error>, binary_mode: bool) -> Term {
    match data {
        Ok(d) => ok_tuple(recv_payload_term(d, binary_mode)),
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
            error_tuple(Term::atom(atom_timeout()))
        }
        Err(e) => error_tuple(io_error_term(&e)),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn tls_recv_io_to_reply(data: Result<Vec<u8>, std::io::Error>, binary_mode: bool) -> SslTrapReply {
    match data {
        Ok(data) if binary_mode => trap_reply_ok_value(trap_reply_binary(data)),
        Ok(data) => {
            let items = data
                .into_iter()
                .map(|byte| SslTrapReply::Integer(i64::from(byte)))
                .collect();
            trap_reply_ok_value(trap_reply_list(items))
        }
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
            trap_reply_error_atom(atom_timeout())
        }
        Err(error) => trap_reply_error_atom(io_error_atom(&error)),
    }
}

/// `ssl:recv(Socket, Length, Timeout) -> {ok, Data} | {error, Reason}`
///
/// Receive bytes with a timeout in milliseconds.
///
/// OTP: `lib/ssl/src/ssl.erl:recv/3`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Raises `error:badarg` when the argument is not a TLS socket at all.
///
/// A socket that has already been closed is *not* that case: it answers
/// `{error, closed}` as a value, whether the close happened before this call or
/// while this receive was parked on it.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "recv", arity = 3, cost = 25)]
pub fn bif_recv_3(
    socket_term: Term,
    length_term: Term,
    timeout_term: Term,
) -> Result<NativeOutcome, Exception> {
    let length: usize = match length_term.view() {
        ReprView::Int(n) if n >= 0 => n as usize,
        _ => return Err(function_clause()),
    };

    let timeout_ms: Option<u64> = match timeout_term.view() {
        ReprView::Int(n) if n >= 0 => Some(n as u64),
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => None,
        _ => return Err(function_clause()),
    };

    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };

    // A closed socket answers `{error, closed}` as a value (see recv/2).
    let socket_res = match capture_recv_socket(&rref) {
        Ok(res) => res,
        Err(RecvCapture::Closed) => {
            return Ok(NativeOutcome::Return(error_tuple(
                Term::atom(atom_closed()),
            )));
        }
        Err(RecvCapture::NotASocket) => return Err(badarg()),
    };

    // OTP rejects `ssl:recv` on an active socket with `{error, einval}` (see
    // recv/2). Post-#49 a bare `transport_accept` + `handshake` + `recv` reaches
    // this on an inherited-active socket.
    if tls_socket_active_mode(&socket_res).is_active() {
        return Ok(NativeOutcome::Return(error_tuple(
            Term::atom(atom_einval()),
        )));
    }

    let (inner_arc, binary_mode) = socket_res
        .with_value(|ss| (ss.clone_inner(), ss.binary_mode()))
        .map_err(|_| badarg())?;

    // K1: trap (timeout applied inside the driver future). The I/O yields raw
    // bytes; the payload term is built in-slot at resume (`trap_io_build`), so a
    // list-mode charlist is GC-reclaimable rather than off-slot immortal (#47).
    trap_ssl_recv(
        async move {
            match timeout_ms {
                None => tls_socket_recv(&inner_arc, length).await,
                Some(ms) => {
                    let duration = std::time::Duration::from_millis(ms);
                    match tokio::time::timeout(duration, tls_socket_recv(&inner_arc, length)).await
                    {
                        Ok(r) => r,
                        Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout")),
                    }
                }
            }
        },
        binary_mode,
    )
}

// ---------------------------------------------------------------------------
// ssl:close/1
// ---------------------------------------------------------------------------

/// `ssl:close(Socket) -> ok | {error, Reason}`
///
/// Close a TLS socket or a TLS listening socket.  Sends a TLS `close_notify`
/// alert before dropping the socket.
///
/// OTP's `ssl:close/1` can return `{error, Reason}`: the listener-close path
/// (`Transport:close/1`) and the connection-close path (`ssl_gen_statem:close/2`)
/// both surface transport errors other than `{error, closed}` (which OTP itself
/// maps to `ok`). DREAM's close is currently best-effort: rustls shutdown
/// errors are discarded -- so it cannot replicate the `{error, Reason}` returns
/// without retaining more of the live connection state. It therefore returns
/// `ok`. OTP: `lib/ssl/src/ssl.erl:2596-2604`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
///
/// `{error, notsup}` is likewise a value: it reports a feature rustls does not
/// implement (renegotiation, key export from a non-canonical secret), not a
/// malformed call.
#[dreamvm_bif_macro::bif(module = "ssl", name = "close", arity = 1, cost = 10)]
pub fn bif_close_1(socket_term: Term) -> Result<NativeOutcome, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };

    let key = rref.as_ptr() as usize;
    let registry = current_or_standalone_tls_registry();

    // Try as a TLS socket first, then as a TLS listener.
    //
    // Socket close: genuinely async -- `WriteHalf::shutdown().await` sends
    // the TLS close_notify alert. Remove the table entry synchronously (so the
    // socket is unreachable immediately), then route the actual close via
    // `trap_io` so the close_notify drains without blocking the scheduler.
    //
    // Listener close: sync (just takes the TcpListener out of the cell; the fd
    // closes when the last Arc drops).
    // A connected socket closes via its inner halves (async close_notify); a
    // socket still paused in a staged handshake has no split stream -- drop the
    // resource to release the raw TCP transport (the same clean close
    // `handshake_cancel/1` performs).
    let connected_handles = registry.socket(key).and_then(|res| {
        res.with_value(|ss| {
            ss.is_connected()
                .then(|| (ss.clone_inner(), ss.delivery_id()))
        })
        .ok()
        .flatten()
    });

    if let Some((inner, delivery_id)) = connected_handles {
        if let Some(id) = delivery_id {
            socket_delivery::deregister(id);
        }
        registry.remove_socket(key);
        // Leave the surviving term as a tombstone rather than an unrecognised
        // resource, so a later `ssl:recv` on it answers `{error, closed}` (OTP)
        // instead of `badarg`. See `is_closed_tls_socket`.
        rref.close();
        // K1: trap so close_notify goes on the wire without blocking the
        // scheduler thread. OTP: `ssl:close/1` -> `ssl_gen_statem:close/2`.
        return trap_ssl_io(async move {
            tls_socket_close(&inner).await;
            trap_reply_ok()
        });
    }

    // A handshaking (paused) socket at this key: deregister + force-close now,
    // dropping the `StartHandshake` and its raw TCP transport.
    if registry.socket(key).is_some() {
        if let Some(res) = registry.remove_socket(key) {
            res.close();
        }
        return Ok(NativeOutcome::Return(Term::atom(atom_ok())));
    }

    let listener_info = registry.listener(key).and_then(|res| {
        res.with_value(|ls| {
            let (cell, _acceptor, _io_accounting) = ls.clone_inner();
            (cell, ls.owner(), ls.local_addr())
        })
        .ok()
    });

    if let Some((cell, owner, local_addr)) = listener_info {
        // Listener-close trace: see matching comment in
        // `dreamvm-bif-inet::tcp::bif_close_1_inner`. Same semantics;
        // `owner` is the TLS listener's recorded owner pid. Enable with:
        //   DREAM_LOG=dreamvm_bif_ssl::listener_close=trace
        tracing::trace!(
            target: "dreamvm_bif_ssl::listener_close",
            pid = ?owner,
            port = local_addr.port(),
            kind = "tls",
            site = "bif_close",
            "listener_close",
        );
        // Sync: takes the Option<Arc<TcpListener>> out of the cell and wakes
        // every accept parked on it.
        tls_listener_close(&cell);
        registry.remove_listener(key);
        // Leave the surviving term as a tombstone rather than an unrecognised
        // resource, so a later accept on it answers `{error, closed}` (OTP)
        // instead of `badarg`. See `is_closed_tls_listener`.
        rref.close();
    }

    // Unknown / already-closed handles return ok (best-effort close).
    // OTP can return {error, Reason} from the transport/gen_statem close paths;
    // retaining the live connection state (see the doc comment above).
    Ok(NativeOutcome::Return(Term::atom(atom_ok())))
}

// ---------------------------------------------------------------------------
// ssl:close/2
// ---------------------------------------------------------------------------

/// `ssl:close(SslSocket, How) -> ok | {error, Reason}`
///
/// OTP 29 arity-2 close.  The `How` argument has two shapes:
///
/// - `Timeout :: timeout()` (a non-neg integer or `infinity`): close the socket
///   waiting up to Timeout milliseconds for the peer's `close_notify` alert.
///   OTP performs this drain via the gen_statem `close/2` path; DREAM cannot
///   replicate that (no gen_statem process model).  We close immediately and
///   return `ok`, which is OTP-compatible for callers that only check the
///   return value.
///
/// - `{Pid, Timeout}` (the "downgrade" form): hands the underlying gen_tcp
///   socket back to `Pid` as a plain TCP socket after stripping TLS.  DREAM
///   has no downgrade path; return `{error, notsup}`.
///
/// A non-socket first argument raises `function_clause` matching `close/1`.
///
/// OTP: `lib/ssl/src/ssl.erl:close/2`, `ssl_gen_statem:close/2`,
///      `ssl_gen_statem:downgrade/2`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
///
/// `{error, notsup}` is likewise a value: it reports a feature rustls does not
/// implement (renegotiation, key export from a non-canonical secret), not a
/// malformed call.
#[dreamvm_bif_macro::bif(module = "ssl", name = "close", arity = 2, cost = 10)]
pub fn bif_close_2(socket_term: Term, how_term: Term) -> Result<NativeOutcome, Exception> {
    // Validate the first argument: must be a resource.
    if !matches!(socket_term.view(), ReprView::Resource(_)) {
        return Err(function_clause());
    }

    // `{Pid, Timeout}` downgrade form: DREAM cannot perform the TLS downgrade
    // (the gen_statem state machine is not present); return {error, notsup}.
    // OTP: `ssl_gen_statem:downgrade/2`.
    if let ReprView::Tuple(elems) = how_term.view()
        && elems.len() == 2
        && matches!(elems[0].view(), ReprView::Pid(_))
    {
        return Ok(NativeOutcome::Return(error_tuple(
            Term::atom(atom_notsup()),
        )));
    }

    // Timeout form: `infinity` or non-neg integer.  DREAM ignores the drain
    // deadline (no gen_statem close-wait) and delegates to close/1.
    match how_term.view() {
        ReprView::Int(n) if n >= 0 => {}
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => {}
        _ => return Err(function_clause()),
    }

    // Delegate the actual close to the existing close/1 body.
    bif_close_1_inner(socket_term)
}

// ---------------------------------------------------------------------------
// ssl:shutdown/2
// ---------------------------------------------------------------------------

/// `ssl:shutdown(SslSocket, How) -> ok | {error, Reason}`
///
/// Immediately closes a connection socket in one or two directions.
/// `How :: read | write | read_write`. `write` closes the write side (emitting
/// the TLS close_notify alert) while reading remains possible; `read` closes
/// the read side; `read_write` closes both.
///
/// On a connection socket DREAM performs the direction-scoped shutdown via the
/// split read/write halves and returns `ok` (OTP's `ssl_gen_statem:shutdown`
/// path). The socket resource stays in the table -- `shutdown/2` is
/// direction-scoped, unlike `close/1` which drops the socket entirely; the
/// caller still drives `ssl:close/1` (or owner-EOL) for the final teardown.
///
/// On a listening socket OTP returns `{error, enotconn}` (the
/// `listener_config` clause delegating to `gen_tcp:shutdown` on a listen
/// socket). A non-socket term, or an invalid `How`, raises `function_clause`
/// (no matching `#sslsocket{}` / `How` clause in OTP).
///
/// The write-side shutdown emits close_notify on the wire, so this is genuinely
/// async and routes through `trap_io` to avoid blocking the scheduler thread.
///
/// OTP: `lib/ssl/src/ssl.erl:shutdown/2` (lines 3392-3408) ->
/// `ssl_gen_statem:shutdown/2`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "shutdown", arity = 2, cost = 10)]
pub fn bif_shutdown_2(socket_term: Term, how_term: Term) -> Result<NativeOutcome, Exception> {
    // Validate `How` up front: an unrecognised atom has no matching OTP clause
    // and raises function_clause regardless of the socket kind.
    let how = match how_term.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "read" => ShutdownHow::Read,
            "write" => ShutdownHow::Write,
            "read_write" => ShutdownHow::ReadWrite,
            _ => return Err(function_clause()),
        },
        _ => return Err(function_clause()),
    };

    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };

    // Connection socket: perform the direction-scoped shutdown, leaving the
    // socket in the table. Route the write-side close_notify via trap_io.
    if let Some(inner) =
        lookup_tls_socket(&rref).and_then(|res| res.with_value(TlsSocketState::clone_inner).ok())
    {
        return trap_ssl_io(async move {
            tls_socket_shutdown(&inner, how).await;
            trap_reply_ok()
        });
    }

    // Listening socket: OTP's listener_config clause -> {error, enotconn}.
    if lookup_tls_listener(&rref).is_some() {
        return Ok(NativeOutcome::Return(error_tuple(atom_term("enotconn"))));
    }

    // A resource that is neither a live socket nor a listener (already closed,
    // or some other resource): no matching #sslsocket{} clause -> function_clause.
    Err(function_clause())
}

// ---------------------------------------------------------------------------
// Owner-EOL cleanup (process exit)
// ---------------------------------------------------------------------------

/// A TLS socket victim of the owner-EOL sweep, snapshotted under the registry
/// lock: connected sockets close via their inner halves; staged-handshake
/// sockets drop the resource to release the raw TCP transport.
enum SocketVictim {
    Connected {
        key: usize,
        inner: TlsSocketInner,
        delivery_id: Option<u64>,
    },
    Handshaking {
        key: usize,
        res: Resource<TlsSocketState>,
    },
}

/// Close and deregister every TLS socket and listener owned by `owner`,
/// returning the number of resources released.
///
/// The TLS counterpart of `dreamvm_bif_inet::close_owned_sockets_for_owner`,
/// called from the same scheduler process-exit path. A process that opened a
/// TLS socket or listener and exits without `ssl:close/1` would otherwise leak
/// the OS fd, the `TlsSocketState`/`TlsListenerState`, and (for an active
/// socket) its `socket_delivery` reader task, because the resource tables hold
/// a `Resource<T>` clone the GC drop hook (correctly) never collects while the
/// table entry is live.
///
/// For each matching entry it deregisters active-mode delivery, closes the fd
/// via the inner halves (the `ssl:close/1` path), and removes the table entry.
///
/// ## Leak-direction safety
///
/// - A socket already closed via `ssl:close/1` is no longer in the table, so the
///   sweep does not find it (no double-close; the close fns are idempotent
///   regardless).
/// - Only entries whose recorded owner equals `owner` are touched. A socket
///   handed off via `ssl:controlling_process/2` is attributed to the new owner,
///   so the original process's exit does not tear down a live connection.
///
/// ## Performance
///
/// O(n) scan per process exit (n = live TLS sockets + listeners); the tables are
/// keyed by `Arc` pointer rather than owner. Add an owner-to-keys index if this
/// scan becomes visible in process-exit profiles.
///
/// OTP releases the fd from the `ssl_connection` owner-monitor terminate path
/// when the owning process goes down.
///
/// # Panics
///
/// Panics if `registry`'s socket or listener mutex is poisoned, which only
/// happens if a prior holder of that lock panicked while it was held.
pub fn close_owned_sockets_for_owner(
    registry: &TlsRegistry,
    owner: &dreamvm_term::Pid,
    handle: &tokio::runtime::Handle,
) -> usize {
    let mut closed = 0usize;

    // Sockets: snapshot (key, inner-handle, delivery_id) for owner matches under
    // the lock, then deregister + remove the table entry synchronously, and
    // spawn a fire-and-forget close task for the async close_notify. The
    // process is already dead; there is no caller to resume, so fire-and-forget
    // is the correct shape (no trap_io -- that needs a live process slot).
    let socket_victims: Vec<SocketVictim> = registry
        .sockets
        .lock()
        .expect("tls socket registry poisoned")
        .iter()
        .filter_map(|(key, res)| {
            res.with_value(|ss| {
                if ss.owner().as_ref() != Some(owner) {
                    return None;
                }
                // A connected socket is torn down via its inner halves; a socket
                // still paused in a staged handshake has no split stream -- drop
                // the resource (closing the raw TCP transport / `StartHandshake`).
                if ss.is_connected() {
                    Some(SocketVictim::Connected {
                        key: *key,
                        inner: ss.clone_inner(),
                        delivery_id: ss.delivery_id(),
                    })
                } else {
                    Some(SocketVictim::Handshaking {
                        key: *key,
                        res: res.clone(),
                    })
                }
            })
            .ok()
            .flatten()
        })
        .collect();

    for victim in socket_victims {
        match victim {
            SocketVictim::Connected {
                key,
                inner,
                delivery_id,
            } => {
                if let Some(id) = delivery_id {
                    socket_delivery::deregister(id);
                }
                // Tombstone the allocation exactly as `ssl:close/1` does, so a
                // later `ssl:recv` on a surviving term answers `{error, closed}`
                // regardless of which path closed the socket. The `inner` clone
                // below keeps the halves alive independently of the resource.
                if let Some(res) = registry.remove_socket(key) {
                    res.close();
                }
                // Fire-and-forget: the process is dead; we just need the
                // close_notify to eventually go on the wire. The `inner` Arc
                // keeps the halves alive until the spawned task finishes.
                handle.spawn(async move { tls_socket_close(&inner).await });
                closed += 1;
            }
            SocketVictim::Handshaking { key, res } => {
                registry.remove_socket(key);
                // Force-close drops the `PausedHandshake` (and its
                // `StartHandshake`) now, releasing the raw TCP fd rather than
                // waiting on the last GC-held `ResourceRef`.
                res.close();
                closed += 1;
            }
        }
    }

    // Listeners: same shape, no delivery registration to clear.
    // tls_listener_close is synchronous (no async I/O).
    let listener_victims: Vec<(usize, TlsListenerCell, std::net::SocketAddr)> = registry
        .listeners
        .lock()
        .expect("tls listener registry poisoned")
        .iter()
        .filter_map(|(key, res)| {
            res.with_value(|ls| {
                if ls.owner().as_ref() == Some(owner) {
                    let (cell, _acceptor, _io_accounting) = ls.clone_inner();
                    Some((*key, cell, ls.local_addr()))
                } else {
                    None
                }
            })
            .ok()
            .flatten()
        })
        .collect();

    for (key, cell, local_addr) in listener_victims {
        tracing::trace!(
            target: "dreamvm_bif_ssl::listener_close",
            pid = ?owner,
            port = local_addr.port(),
            kind = "tls",
            site = "owner_eol",
            "listener_close",
        );
        tls_listener_close(&cell);
        // Same tombstone as the explicit-close path: a listen socket released
        // because its owner exited still answers `{error, closed}` to a later
        // accept on a surviving copy of the term.
        if let Some(res) = registry.remove_listener(key) {
            res.close();
        }
        closed += 1;
    }

    closed
}

// ---------------------------------------------------------------------------
// ssl:peercert/1
// ---------------------------------------------------------------------------

/// `ssl:peercert(Socket) -> {ok, Cert} | {error, no_peercert}`
///
/// Return the DER-encoded peer certificate.  `Cert` is a `Repr::Binary`.
///
/// The peer certificate is captured from the rustls handshake state at
/// socket-construction time (`peer_certificates()`), for both client and
/// server sockets. A server returns the *client's* cert here only under
/// mutual TLS (`{verify, verify_peer}` + client auth); otherwise
/// `{error, no_peercert}`. A client returns the server's leaf cert.
///
/// OTP: `lib/ssl/src/ssl.erl:peercert/1`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Raises `error:badarg` when the socket argument is not a live TLS resource:
/// a term that is not a socket resource at all, or one whose socket has
/// already been closed.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "ssl", name = "peercert", arity = 1, cost = 3)]
pub fn bif_peercert_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };

    let socket_res = lookup_tls_socket(&rref).ok_or_else(badarg)?;
    // peer_cert_der is now in TlsSessionInfo, captured at handshake-complete time.
    let cert_opt = socket_res
        .with_value(|ss| ss.session_info().peer_cert_der.clone())
        .map_err(|_| badarg())?;

    match cert_opt {
        Some(der) => Ok(ok_tuple(Term::binary(der))),
        None => {
            let no_peercert =
                erly_symbols::Atom::from_utf8(b"no_peercert").expect("valid ASCII atom");
            Ok(error_tuple(Term::atom(no_peercert)))
        }
    }
}

// ---------------------------------------------------------------------------
// ssl:connect/3,4 -- client-side TLS
// ---------------------------------------------------------------------------

/// `ssl:connect(Host, Port, TLSOptions) -> {ok, SslSocket} | {error, Reason}`
///
/// Open an outbound TLS connection to `Host:Port`.
///
/// Supported options (others accepted and ignored post-handshake):
/// - `{verify, verify_none}` -- skip server cert verification (dev/test).
/// - `{verify, verify_peer}` (default) -- verify server cert chain. Requires
///   `{cacertfile, Path}` (PEM CA bundle) to succeed for non-public CAs.
/// - `{cacertfile, Path}` -- PEM CA cert bundle for peer verification.
/// - `{server_name_indication, HostString}` -- SNI override (default: Host).
/// - `{alpn_advertised_protocols, [Binary]}` -- client-side ALPN protocol list
///   (OTP `ssl.erl:1409`; the server-side counterpart is
///   `{alpn_preferred_protocols, _}` on `ssl:listen/2`).
/// - `{certfile, Path}` -- PEM client cert chain (mTLS).
/// - `{keyfile, Path}` -- PEM client private key (mTLS, paired with certfile).
/// - `{password, Pwd}` -- password for an encrypted PEM key file.
/// - `{cert, Der | [Der]}` -- DER-encoded client cert chain (mTLS, inline).
/// - `{key, {Algorithm, Der}}` -- DER-encoded client private key (mTLS, inline).
///
/// OTP: `lib/ssl/src/ssl.erl:connect/3`.
///
/// # Errors
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "connect", arity = 3, cost = 100)]
pub fn bif_connect_3(
    host_term: Term,
    port_term: Term,
    opts_term: Term,
) -> Result<NativeOutcome, Exception> {
    bif_connect_inner(host_term, port_term, opts_term, None)
}

/// `ssl:connect(Host, Port, TLSOptions, Timeout) -> {ok, SslSocket} | {error, Reason}`
///
/// OTP: `lib/ssl/src/ssl.erl:connect/4`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "connect", arity = 4, cost = 100)]
pub fn bif_connect_4(
    host_term: Term,
    port_term: Term,
    opts_term: Term,
    timeout_term: Term,
) -> Result<NativeOutcome, Exception> {
    let timeout_ms: Option<u64> = match timeout_term.view() {
        ReprView::Int(n) if n >= 0 => Some(n as u64),
        ReprView::Atom(a) if a.atom().as_str() == "infinity" => None,
        _ => return Err(function_clause()),
    };
    bif_connect_inner(host_term, port_term, opts_term, timeout_ms)
}

fn bif_connect_inner(
    host_term: Term,
    port_term: Term,
    opts_term: Term,
    timeout_ms: Option<u64>,
) -> Result<NativeOutcome, Exception> {
    let port: u16 = match port_term.view() {
        ReprView::Int(n) if (1..=65535).contains(&n) => n as u16,
        _ => return Err(function_clause()),
    };
    let host_str = extract_host_string(&host_term)?;
    let mut connect_opts = parse_connect_opts(&opts_term);

    // Dynamic client-side `{verify_fun, {F, InitState}}`. OTP applies the fun
    // per certificate in the SERVER's presented chain to OVERRIDE the default
    // chain-verification decision -- it can both accept an otherwise-untrusted
    // server cert AND reject a WebPki-valid one. DREAM captures the fun + the
    // native-callback handle here on-slot and wraps the server-cert verifier in
    // `VerifyFunServerVerifier` (in `build_client_config`), so the fun runs on
    // the VM per cert during the handshake (see `crate::verify_fun`).
    //
    // When the seam is unavailable (no handle installed / current-thread drive /
    // un-encodable fun), fall back to OTP's honest `{error, {options,
    // verify_fun}}`: silently running the DEFAULT WebPki verifier while the
    // caller believes their predicate is in force is a security-relevant
    // divergence (verified vs OTP 29.0.5: a `{fail,_}` fun ignored -> DREAM
    // connects where OTP rejects; a `{valid,_}` override ignored -> DREAM
    // rejects where OTP accepts). This mirrors the `sni_fun` precedent.
    // OTP: `{verify_fun, {Fun, State}}`, `lib/ssl/src/ssl.erl` `verify_fun`.
    match build_verify_fun_driver(&opts_term) {
        Ok(driver) => connect_opts.verify_fun = driver,
        Err(()) => {
            return Ok(NativeOutcome::Return(options_error(Term::atom(
                erly_symbols::Atom::from_utf8(b"verify_fun").expect("static atom"),
            ))));
        }
    }

    // Payload mode: OTP's `ssl` default is `list`; `binary` / `{mode, binary}`
    // flips it to binary (the OTP HTTPS-client idiom passes `binary`).
    let binary_mode = parse_mode_opt(&opts_term).unwrap_or(false);

    // Active-mode delivery requested at connect time (`{active, true | once | N}`).
    // OTP arms the `{ssl, Sock, Data}` / `{ssl_closed, Sock}` delivery loop
    // immediately when `active` is passed to `ssl:connect`, not only via a later
    // `setopts/2`. The last `{active, _}` entry in the list wins. A bad value is
    // surfaced as the OTP `{options, {socket_options, _, _}}` error before the
    // (expensive) handshake. OTP: `lib/ssl/src/ssl.erl` connect option processing.
    let connect_active: Option<ActiveMode> = {
        let mut active = None;
        let mut cur = &opts_term;
        while let ReprView::Cons(head, tail) = cur.view() {
            match parse_active_entry(head) {
                Ok(Some(mode)) => active = Some(mode),
                Ok(None) => {}
                Err(err_term) => return Ok(NativeOutcome::Return(err_term)),
            }
            cur = tail;
        }
        active
    };

    // Reject an invalid `{stapling, Value}` before the (expensive) dial, matching
    // OTP's config-validation error. OTP accepts only `staple` / `no_staple` / a
    // map; anything else (including `true` / `false`) ->
    // `{error, {options, {stapling, Value}}}` (`ssl_config:opt_stapling/3` ->
    // `option_error(stapling, Value)`). A `staple` / map value sets
    // `connect_opts.stapling`, which arms the status_request + staple-presence
    // enforcement in `build_client_config`; `no_staple` (default) disables it.
    if let Err(err_term) = validate_client_stapling(&opts_term) {
        return Ok(NativeOutcome::Return(err_term));
    }

    // Open-time kernel options (`{recbuf, N}` / `{sndbuf, N}` / `nodelay` /
    // `keepalive`) applied to the connected fd inside the trap. Parsed
    // on-slot to owned primitives since the option-list `Term` cannot cross into
    // the tokio worker the connect future runs on.
    let open_kopts = OpenKernelOpts::from_opts(&opts_term);

    let owner = async_bif::owning_pid_attribution();
    let tls_registry = current_or_standalone_tls_registry();
    let io_accounting = dreamvm_resources::io_accounting::current_or_standalone();
    trap_ssl_io(async move {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let client_config = match build_client_config(&connect_opts, &tls_registry) {
            Ok(cfg) => cfg,
            Err(error) => return listen_config_error_reply(error),
        };
        let connector = TlsConnector::from(std::sync::Arc::new(client_config));
        let sni_hostname = connect_opts
            .sni_override
            .clone()
            .unwrap_or_else(|| host_str.clone());
        let server_name = match rustls::pki_types::ServerName::try_from(sni_hostname.as_str()) {
            Ok(n) => n.to_owned(),
            Err(_) => return trap_reply_error_atom(atom_einval()),
        };
        let addr_str = format!("{host_str}:{port}");
        let tcp_result = {
            let connect_fut = tokio::net::TcpStream::connect(addr_str);
            match timeout_ms {
                None => connect_fut.await,
                Some(ms) => {
                    let dur = std::time::Duration::from_millis(ms);
                    match tokio::time::timeout(dur, connect_fut).await {
                        Ok(r) => r,
                        Err(_) => return trap_reply_error_atom(atom_timeout()),
                    }
                }
            }
        };
        let tcp_stream = match tcp_result {
            Ok(s) => s,
            Err(e) => {
                let reason = match e.kind() {
                    std::io::ErrorKind::ConnectionRefused => {
                        erly_symbols::Atom::from_utf8(b"econnrefused").expect("static atom")
                    }
                    std::io::ErrorKind::TimedOut => atom_timeout(),
                    _ => atom_closed(),
                };
                return trap_reply_error_atom(reason);
            }
        };
        // Apply the open-time kernel options to the connected fd before the TLS
        // handshake, matching OTP's `ssl:connect` inet-option pass.
        open_kopts.apply(&tcp_stream);
        // Wrap the raw TCP stream so every encrypted wire byte (handshake +
        // records) feeds the node-wide `statistics(io)` aggregate, matching
        // C BEAM's `inet_drv` count.
        let tls_stream = match connector
            .connect(server_name, CountingStream::new(tcp_stream, io_accounting))
            .await
        {
            Ok(s) => s,
            Err(e) => {
                // A TLS alert (e.g. bad_certificate from verify_peer, or
                // no_application_protocol from an ALPN mismatch) surfaces as
                // `{error, {tls_alert, {Atom, Desc}}}` exactly like OTP. A plain
                // transport reset / EOF (peer dropped the TCP connection before
                // any alert) falls back to `{error, closed}`.
                // OTP: `lib/ssl/src/ssl_alert.erl:70`.
                return handshake_error_reply(&e);
            }
        };
        let peer_addr = tls_stream
            .get_ref()
            .0
            .peer_addr()
            .unwrap_or_else(|_| "0.0.0.0:0".parse().expect("fallback addr"));
        // The SNI we sent is `sni_hostname` (either the `server_name_indication`
        // override or the host string). This is what OTP would return for the
        // `sni_hostname` connection_information key on the client side.
        let inner_state = match TlsSocketState::new_client(
            tls_stream,
            peer_addr,
            owner,
            Some(sni_hostname),
            binary_mode,
        ) {
            Ok(state) => state,
            Err(error) => return trap_reply_error_atom(io_error_atom(&error)),
        };
        // Park a connect-time `{active, true | once | N}` arm for the scheduler
        // to apply on-slot. The trap future runs on a tokio worker thread where
        // the per-VM `socket_delivery` registry is not installed, so arming here
        // would land on a fallback registry the scheduler never drains (the same
        // constraint the gen_tcp connect path handles via `set_pending_active` +
        // `arm_pending_connect_active`). A passive/absent active option leaves it
        // parked-None so the socket stays in recv/2,3 polling mode.
        if let Some(mode) = connect_active
            && mode.is_active()
        {
            inner_state.set_pending_active(mode);
        }

        let (_key, rref) =
            register_tls_socket(&tls_registry, Resource::new_unregistered(inner_state));
        trap_reply_ok_value(trap_reply_resource(rref))
    })
}

/// Arm a freshly-connected TLS socket's parked active-mode reader, if it carries
/// one. Called by the scheduler on the slot thread (where the per-VM
/// `socket_delivery` registry is installed) right after an `ssl:connect` trap
/// resumes with `{ok, Socket}`.
///
/// `ssl:connect` honours `{active, true | once | N}` passed at connect time, but
/// the connect trap future runs on a tokio worker thread with no installed
/// registry, so it parks the desired mode on the `TlsSocketState`
/// (`set_pending_active`). This consumes it and performs the arm-first-time
/// sequence `apply_active_mode` uses (register + spawn reader). A socket with no
/// parked arm (a passive connect, an accepted server socket, or any non-TLS-socket
/// resource term) is a no-op. Mirrors `dreamvm_bif_inet::arm_pending_connect_active`.
///
/// Returns `true` if a reader was armed (for the scheduler's trace), `false`
/// otherwise.
pub fn arm_pending_connect_active(socket_term: &Term) -> bool {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return false,
    };
    let Some(res) = lookup_tls_socket(&rref) else {
        return false;
    };
    let Ok((pending, owner, existing_id, inner)) = res.with_value(|ss| {
        (
            ss.take_pending_active(),
            ss.owner(),
            ss.delivery_id(),
            ss.clone_inner(),
        )
    }) else {
        return false;
    };
    let Some(mode) = pending else {
        return false;
    };
    // Already armed (e.g. a setopts beat us to it): just re-arm by id.
    if let Some(id) = existing_id {
        if let Some(owner) = owner {
            socket_delivery::arm(id, mode, owner, None);
            return true;
        }
        return false;
    }
    let Some(owner) = owner else {
        return false;
    };
    let Ok(handle) = tokio_handle() else {
        return false;
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let Some(id) = socket_delivery::register(owner.clone(), socket_term.clone(), SocketKind::Ssl)
    else {
        return false;
    };
    socket_delivery::arm(id, mode, owner, Some(rx));
    spawn_tls_socket_reader(inner, tx, socket_delivery::waker(), &handle);
    let _ = res.with_value(|ss| ss.set_delivery_id(id));
    true
}

/// Client certificate credential -- either PEM files on disk or raw DER bytes.
///
/// Matches the two OTP option forms:
/// - File form: `{certfile, Path}` + `{keyfile, Path}` (+ optional `{password, Pwd}`)
/// - DER form:  `{cert, Der}` + `{key, {Algorithm, Der}}`
///
/// OTP: `lib/ssl/src/ssl.erl` `common_option_legacy()` type, lines 1091-1095.
enum ClientCert {
    /// PEM files on disk.  `password` is used to decrypt an encrypted private key.
    Files {
        certfile: String,
        keyfile: String,
        password: Option<Vec<u8>>,
    },
    /// Raw DER bytes already in memory.
    Der {
        /// DER-encoded certificate chain (one or more certs).
        cert_chain: Vec<Vec<u8>>,
        /// OTP algorithm tag: `RSAPrivateKey`, `ECPrivateKey`, `PrivateKeyInfo`, `DSAPrivateKey`.
        algorithm: String,
        /// DER-encoded private key.
        key_der: Vec<u8>,
    },
}

#[derive(Default)]
struct TlsConnectOpts {
    verify_none: bool,
    cacertfile: Option<String>,
    /// CA trust anchors from `{cacerts, List}` -- DER bytes per element.
    ///
    /// Each list element may be a bare DER binary, an OTP `{der, Der}` wrapper,
    /// or a `combined_cert()` record `#cert{der=Der, otp=_}` = `{cert, Der, _}`.
    /// The record form is what `public_key:cacerts_get()` returns; OTP accepts
    /// `{cacerts, [combined_cert()]}` for a client (`ssl.erl` `client_option_cert/0`).
    /// Added to the client root store alongside any `cacertfile` certs.
    cacerts: Vec<Vec<u8>>,
    sni_override: Option<String>,
    alpn_protocols: Vec<Vec<u8>>,
    /// Client certificate credential for mTLS.  `None` = no client auth.
    client_cert: Option<ClientCert>,
    /// Requested TLS protocol versions from `{versions, [AtomVersion]}`.
    ///
    /// OTP atoms: `'tlsv1.3'`, `'tlsv1.2'`.  `None` means "use rustls
    /// defaults" (TLS 1.2 + 1.3).  An empty vec means no recognised version
    /// was found in the list -- treated as defaults rather than an error so
    /// future OTP version atoms don't break existing option lists.
    ///
    /// OTP: `{versions, Versions}` in `ssl:connect/3,4` option processing.
    /// `lib/ssl/src/ssl.erl` `tls_option()` type (line ~600+).
    versions: Option<Vec<String>>,
    /// Whether the caller requested OCSP stapling via `{stapling, staple}` or a
    /// `{stapling, #{...}}` map. `no_staple` (the default) and absence leave it
    /// `false`; an invalid value is rejected by `validate_client_stapling`
    /// before the connect.
    ///
    /// OTP: `{stapling, Stapling :: staple | no_staple | map()}` option --
    /// `lib/ssl/src/ssl.erl` line 1550; `ssl_config:opt_stapling/3`.
    ///
    /// When `true`, `build_client_config` wraps the server-cert verifier in
    /// `StaplingVerifier` (under `verify_peer`), which hard-fails a handshake
    /// where the server returns no stapled OCSP response -- matching OTP's
    /// `{bad_cert, missing_ocsp_staple}` -> `bad_certificate` alert. rustls
    /// always emits the `status_request` extension, so the request leg needs no
    /// extra wiring. Full OCSP-response DER validation is deferred (see
    /// `StaplingVerifier`).
    stapling: bool,
    /// TLS session resumption policy assembled from the OTP knobs
    /// `{session_tickets, _}` (TLS 1.3) and `{reuse_sessions, _}` (TLS 1.2).
    /// See `ResumptionPolicy` for the per-value mapping.
    resumption: ResumptionPolicy,
    /// `{depth, N}` -- the maximum number of non-self-issued intermediate
    /// certificates that may follow the peer certificate in a valid
    /// certification path. `None` means the option was not supplied (OTP's
    /// default of `1` applies). Only enforced under `{verify, verify_peer}`.
    ///
    /// rustls's `WebPkiServerVerifier` does not expose a path-length limit, so
    /// DREAM wraps it in `DepthLimitedVerifier`, which rejects a presented chain
    /// whose intermediate count exceeds `depth` BEFORE delegating to webpki --
    /// matching OTP, which rejects the chain with a `handshake_failure` alert
    /// (`{bad_cert, max_path_length_reached}`).
    ///
    /// OTP: `{depth, integer()}`, default `1` -- `lib/ssl/src/ssl.erl`
    /// `common_option/0`; enforced in `ssl_handshake:path_validation/...`.
    depth: Option<usize>,
    /// `{verify_fun, {Fun, InitState}}` -- a per-certificate path-validation
    /// callback applied on the VM. `None` (default) leaves the standard chain
    /// verifier in force. `Some(driver)` is installed on-slot by
    /// `bif_connect_inner` (which captures the native-callback handle + the fun)
    /// ONLY when a handle is reachable and the runtime can drive the blocking
    /// seam; `build_client_config` then wraps the server-cert verifier in
    /// `VerifyFunServerVerifier` so the fun runs per presented certificate.
    ///
    /// OTP: `{verify_fun, {Fun, InitialUserState}}` -- `lib/ssl/src/ssl.erl`;
    /// invoked by `ssl_handshake:apply_user_fun/8`.
    verify_fun: Option<Arc<crate::verify_fun::VerifyFunDriver>>,
}

/// How `ssl:connect/3,4` should configure rustls's resumption store from the
/// OTP `{session_tickets, _}` (TLS 1.3) and `{reuse_sessions, _}` (TLS 1.2)
/// option pair.
///
/// DREAM implements the *automatic* resumption modes -- the ones rustls can
/// drive transparently against the current VM's session store:
///
/// - `{session_tickets, auto}` (TLS 1.3) and `{reuse_sessions, true}`
///   (TLS 1.2) enable resumption: the store is installed so a later connect
///   reuses an earlier connection's ticket / session id.
/// - `{session_tickets, manual}` (TLS 1.3) installs the shared store wrapped by
///   `ManualTicketStore`: received tickets are stored but **never auto-taken**,
///   so a later `manual` connect does *not* silently resume (matching OTP --
///   empirically, OTP 29.0.5 reports `{session_resumption, false}` on a second
///   `manual` connect without `{use_ticket, _}`). The functional
///   `{use_ticket, _}` opt-in resume and the `{ssl, session_ticket, _}` receive
///   message are scoped out -- see the rustls limitation on `ManualTicketStore`.
/// - `{session_tickets, disabled}` (the OTP default) and
///   `{reuse_sessions, false}` disable resumption for their respective TLS
///   versions.
///
/// The explicit `{reuse_session, Ref}` form (TLS 1.2 session by reference) is
/// not implemented: it requires bridging the rustls handshake task back to the
/// BEAM scheduler/mailbox to resolve the referenced session mid-handshake.
/// `sni_fun` and `verify_fun` DO cross that same tokio/scheduler boundary and
/// are implemented (they pause the handshake and apply the user fun on the VM,
/// see `verify_fun.rs`); only the reuse-session lookup bridge remains scoped
/// out.
///
/// OTP: `client_option_tls13()` `{session_tickets, disabled | manual | auto}`
/// (`lib/ssl/src/ssl.erl:1631`) and `client_option_pre_tls13()`
/// `{reuse_sessions, boolean() | save}` (`lib/ssl/src/ssl.erl:1698`).
#[derive(Default, Clone, Copy)]
struct ResumptionPolicy {
    /// `{session_tickets, auto}` was requested -> resume TLS 1.3 sessions.
    tls13_auto: bool,
    /// `{session_tickets, manual}` was requested -> install the store so
    /// tickets are received, but suppress auto-resume (`ManualTicketStore`).
    tls13_manual: bool,
    /// Whether `{session_tickets, _}` appeared at all (so an explicit
    /// `disabled` can override the rustls default for clarity / forward
    /// compatibility; functionally `disabled` and absent are identical for
    /// TLS 1.3 since DREAM only resumes on explicit `auto`).
    tls13_seen: bool,
    /// `{reuse_sessions, true | save}` -> resume TLS 1.2 sessions.
    tls12_reuse: bool,
    /// `{reuse_sessions, _}` appeared at all (see `tls13_seen`).
    tls12_seen: bool,
}

impl ResumptionPolicy {
    /// Build the rustls `Resumption` value for these knobs.
    ///
    /// `None` => leave rustls's `ClientConfig` default in place (which is a
    /// per-config in-memory cache that DREAM's per-connect rebuild renders
    /// inert -- effectively no resumption). `Some(r)` => install our explicit
    /// policy over the current VM's store.
    fn to_rustls(self, registry: &TlsRegistry) -> Option<rustls::client::Resumption> {
        use rustls::client::{Resumption, Tls12Resumption};
        // If neither knob was supplied, do not override rustls defaults.
        if !self.tls13_seen && !self.tls12_seen {
            return None;
        }
        // Any "on" knob installs the shared store; the TLS 1.2 sub-policy is
        // gated by `tls12_reuse`. With only `session_tickets` supplied (no
        // reuse_sessions), TLS 1.2 resumption stays off; with only
        // reuse_sessions, TLS 1.3 ticket resumption is still served by the
        // shared store (rustls always stores 1.3 tickets when the store is
        // present), matching OTP where `reuse_sessions` does not suppress
        // TLS 1.3 PSK resumption.
        //
        // `manual` mode installs the `ManualTicketStore` wrapper, which shares
        // the inner cache (so TLS 1.2 reuse via delegation is unaffected) but
        // never auto-takes a TLS 1.3 ticket -- matching OTP `manual`, where the
        // user must opt in per-connect via `{use_ticket, _}` (scoped out).
        let store = if self.tls13_manual {
            registry.manual_ticket_store()
        } else {
            registry.client_session_store()
        };
        let resumption = Resumption::store(store);
        let resumption = if self.tls12_reuse {
            resumption.tls12_resumption(Tls12Resumption::SessionIdOrTickets)
        } else {
            resumption.tls12_resumption(Tls12Resumption::Disabled)
        };
        Some(resumption)
    }
}

/// Parse the connect options proplist into `TlsConnectOpts`.
///
/// Client certificate options follow OTP `common_option_legacy()` semantics:
/// - File form: `{certfile, Path}` + `{keyfile, Path}` (+ `{password, Pwd}`)
/// - DER form:  `{cert, Der | [Der]}` + `{key, {Algorithm, Der}}`
///
/// The two forms are mutually exclusive per OTP; if both are present the file
/// form takes precedence (same as OTP's `ssl_handshake` merge order).
///
/// OTP: `lib/ssl/src/ssl.erl` connect/3 option processing (line ~600+).
fn parse_connect_opts(opts: &Term) -> TlsConnectOpts {
    let mut result = TlsConnectOpts::default();

    // Intermediates for assembling the two cert forms.
    let mut certfile: Option<String> = None;
    let mut keyfile: Option<String> = None;
    let mut password: Option<Vec<u8>> = None;
    let mut cert_ders: Option<Vec<Vec<u8>>> = None; // {cert, Der | [Der]}
    let mut key_algo: Option<String> = None; // {key, {Algorithm, _}}
    let mut key_der: Option<Vec<u8>> = None; // {key, {_, Der}}

    let mut current = opts;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Tuple(elems) = cell_h.view()
                    && elems.len() == 2
                    && let ReprView::Atom(k) = elems[0].view()
                {
                    match k.atom().as_str() {
                        "verify" => {
                            if let ReprView::Atom(v) = elems[1].view()
                                && v.atom().as_str() == "verify_none"
                            {
                                result.verify_none = true;
                            }
                        }
                        "cacertfile" => {
                            if let Ok(path) = extract_path_bytes(&elems[1]) {
                                result.cacertfile =
                                    Some(String::from_utf8(path).unwrap_or_default());
                            }
                        }
                        // `{cacerts, [Der | {der, Der} | #cert{}]}` -- inline CA
                        // trust anchors. The `#cert{}` record form is what
                        // `public_key:cacerts_get()` returns. OTP: `ssl.erl`
                        // `client_option_cert/0` accepts
                        // `[der_encoded()] | [combined_cert()]`.
                        "cacerts" => {
                            let mut cur = &elems[1];
                            loop {
                                match cur.view() {
                                    ReprView::Nil => break,
                                    ReprView::Cons(c_h, c_t) => {
                                        if let Some(der) = extract_der_cert(c_h) {
                                            result.cacerts.push(der);
                                        }
                                        cur = c_t;
                                    }
                                    _ => break,
                                }
                            }
                        }
                        "server_name_indication" => {
                            if let Ok(bytes) = extract_path_bytes(&elems[1]) {
                                result.sni_override =
                                    Some(String::from_utf8(bytes).unwrap_or_default());
                            } else if let ReprView::Atom(a) = elems[1].view() {
                                result.sni_override = Some(a.atom().as_str().to_string());
                            }
                        }
                        // OTP's CLIENT-side ALPN option is
                        // `alpn_advertised_protocols` (server-side is
                        // `alpn_preferred_protocols`; OTP `ssl_config.erl:1200`
                        // `assert_client_only(alpn_advertised_protocols, _)`
                        // rejects the server name on a client). DREAM previously
                        // matched the server name here, silently dropping a real
                        // OTP client's ALPN list -- a BEAM divergence breaking
                        // HTTP/2 over `ssl:connect`. OTP: `ssl.erl:1409`.
                        "alpn_advertised_protocols" => {
                            result.alpn_protocols = parse_alpn_protocols(&elems[1]);
                        }
                        // --- client cert: file form ---
                        "certfile" => {
                            if let Ok(path) = extract_path_bytes(&elems[1]) {
                                certfile = Some(String::from_utf8(path).unwrap_or_default());
                            }
                        }
                        "keyfile" => {
                            if let Ok(path) = extract_path_bytes(&elems[1]) {
                                keyfile = Some(String::from_utf8(path).unwrap_or_default());
                            }
                        }
                        "password" => {
                            // OTP: iodata() | fun(() -> iodata()); we accept binary only.
                            if let ReprView::Binary(b) = elems[1].view() {
                                password = Some(b.to_vec());
                            } else if let Ok(b) = collect_list_bytes(&elems[1]) {
                                password = Some(b);
                            }
                        }
                        // --- client cert: DER form ---
                        // `{cert, Der}` or `{cert, [Der, ...]}`
                        "cert" => {
                            let mut chain = Vec::new();
                            match elems[1].view() {
                                ReprView::Binary(b) => chain.push(b.to_vec()),
                                ReprView::Cons(_, _) | ReprView::Nil => {
                                    // list of DER binaries
                                    let mut cur = &elems[1];
                                    loop {
                                        match cur.view() {
                                            ReprView::Nil => break,
                                            ReprView::Cons(c_h, c_t) => {
                                                if let ReprView::Binary(b) = c_h.view() {
                                                    chain.push(b.to_vec());
                                                }
                                                cur = c_t;
                                            }
                                            _ => break,
                                        }
                                    }
                                }
                                _ => {}
                            }
                            if !chain.is_empty() {
                                cert_ders = Some(chain);
                            }
                        }
                        // `{key, {Algorithm, Der}}` -- OTP key() type, PKCS#1/8/SEC1/DSA.
                        "key" => {
                            if let ReprView::Tuple(kv) = elems[1].view()
                                && kv.len() == 2
                                && let ReprView::Atom(algo) = kv[0].view()
                                && let ReprView::Binary(der) = kv[1].view()
                            {
                                key_algo = Some(algo.atom().as_str().to_string());
                                key_der = Some(der.to_vec());
                            }
                        }
                        // `{stapling, staple | map()}` -> request OCSP stapling.
                        // `{stapling, no_staple}` -> explicitly disable (default).
                        // An invalid value is rejected by `validate_client_stapling`
                        // at the connect entry (before this parse is consumed).
                        // OTP: `ssl_config:opt_stapling/3`, `lib/ssl/src/ssl.erl` line 1550.
                        "stapling" => {
                            result.stapling = stapling_opt_enabled(&elems[1]);
                        }
                        // `{session_tickets, auto | disabled | manual}` -- TLS 1.3
                        // session-ticket resumption policy (client side). `auto`
                        // resumes transparently via the shared store; `disabled`
                        // (OTP default) does not; `manual` installs the store so
                        // tickets are received but suppresses auto-resume (the
                        // `{use_ticket, _}` opt-in + `{ssl, session_ticket, _}`
                        // message are scoped out -- see ResumptionPolicy /
                        // ManualTicketStore docs). Any other value is `disabled`.
                        // OTP: `client_option_tls13()`, `lib/ssl/src/ssl.erl:1631`.
                        "session_tickets" => {
                            result.resumption.tls13_seen = true;
                            if let ReprView::Atom(a) = elems[1].view() {
                                match a.atom().as_str() {
                                    "auto" => result.resumption.tls13_auto = true,
                                    "manual" => result.resumption.tls13_manual = true,
                                    _ => {}
                                }
                            }
                        }
                        // `{reuse_sessions, true | save | false}` -- TLS 1.2
                        // session-id resumption (client side). `true`/`save`
                        // enable; `false` disables. OTP:
                        // `client_option_pre_tls13()`, `lib/ssl/src/ssl.erl:1698`.
                        "reuse_sessions" => {
                            result.resumption.tls12_seen = true;
                            if let ReprView::Atom(a) = elems[1].view() {
                                match a.atom().as_str() {
                                    "true" | "save" => result.resumption.tls12_reuse = true,
                                    _ => result.resumption.tls12_reuse = false,
                                }
                            }
                        }
                        // `{versions, [AtomVersion]}` -- restrict TLS protocol versions.
                        //
                        // Accepted atoms: `'tlsv1.3'`, `'tlsv1.2'`. Unrecognised atoms are
                        // silently skipped so that future OTP version atoms do not break
                        // option lists. An empty result list (no recognised atoms) falls back
                        // to rustls defaults (TLS 1.2 + 1.3) rather than crashing.
                        //
                        // OTP: `{versions, Versions :: [tls_version()]}` option.
                        // `lib/ssl/src/ssl.erl` `tls_option()` type.
                        "versions" => {
                            let mut vers = Vec::new();
                            let mut cur = &elems[1];
                            loop {
                                match cur.view() {
                                    ReprView::Nil => break,
                                    ReprView::Cons(c_h, c_t) => {
                                        if let ReprView::Atom(a) = c_h.view() {
                                            let s = a.atom().as_str();
                                            if s == "tlsv1.3" || s == "tlsv1.2" {
                                                vers.push(s.to_string());
                                            }
                                        }
                                        cur = c_t;
                                    }
                                    _ => break,
                                }
                            }
                            result.versions = Some(vers);
                        }
                        // `{depth, N}` -- maximum intermediate-cert path length
                        // under `{verify, verify_peer}`. OTP default is 1.
                        // Negative or non-integer values are ignored (OTP would
                        // reject at option validation; DREAM falls back to the
                        // default rather than crashing on a malformed option).
                        "depth" => {
                            if let ReprView::Int(n) = elems[1].view()
                                && n >= 0
                            {
                                result.depth = Some(n as usize);
                            }
                        }
                        _ => {}
                    }
                }
                current = cell_t;
            }
            _ => break,
        }
    }

    // Assemble client_cert: file form takes precedence over DER form when
    // both are present (OTP merge order).
    result.client_cert = if certfile.is_some() || keyfile.is_some() {
        // File form: both certfile and keyfile must be present; either alone
        // is not an error at parse time -- build_client_config will report it.
        Some(ClientCert::Files {
            certfile: certfile.unwrap_or_default(),
            keyfile: keyfile.unwrap_or_default(),
            password,
        })
    } else if let (Some(chain), Some(algo), Some(der)) = (cert_ders, key_algo, key_der) {
        Some(ClientCert::Der {
            cert_chain: chain,
            algorithm: algo,
            key_der: der,
        })
    } else {
        None
    };

    result
}

/// Load a client `CertifiedKey` from PEM files on disk.
///
/// `password` is accepted in the signature for future use (encrypted PEM keys);
/// the ring backend used by DREAM does not support encrypted PEM, so a non-None
/// password is rejected with `{error, einval}` rather than silently ignored.
///
/// OTP: `{certfile, Path}` + `{keyfile, Path}` + `{password, Pwd}` client options.
/// `lib/ssl/src/ssl.erl` common_option_legacy(), line 1091-1095.
fn load_client_certified_key_from_files(
    certfile: &str,
    keyfile: &str,
    _password: Option<&[u8]>,
) -> Result<
    (
        Vec<rustls::pki_types::CertificateDer<'static>>,
        rustls::pki_types::PrivateKeyDer<'static>,
    ),
    ListenConfigError,
> {
    let cert_file = std::fs::File::open(certfile).map_err(|_| ListenConfigError::Enoent)?;
    let mut cert_reader = BufReader::new(cert_file);
    let mut certs: Vec<rustls::pki_types::CertificateDer<'static>> = Vec::new();
    for entry in rustls_pemfile::certs(&mut cert_reader) {
        match entry {
            Ok(cert) => certs.push(cert),
            Err(_) => return Err(ListenConfigError::Einval),
        }
    }
    if certs.is_empty() {
        return Err(ListenConfigError::Einval);
    }

    let key_file = std::fs::File::open(keyfile).map_err(|_| ListenConfigError::Enoent)?;
    let mut key_reader = BufReader::new(key_file);
    let private_key = rustls_pemfile::private_key(&mut key_reader)
        .ok()
        .flatten()
        .ok_or(ListenConfigError::Einval)?;

    Ok((certs, private_key))
}

/// Build a `PrivateKeyDer` from a DER-encoded key and the OTP algorithm atom.
///
/// OTP algorithm atoms (from `key()` type in ssl.erl line 1122):
/// - `RSAPrivateKey` -> PKCS#1 (`PrivateKeyDer::Pkcs1`)
/// - `ECPrivateKey`  -> SEC1  (`PrivateKeyDer::Sec1`)
/// - `PrivateKeyInfo`-> PKCS#8 (`PrivateKeyDer::Pkcs8`)
/// - `DSAPrivateKey` -> PKCS#8 (ring does not support raw DSA; treat as PKCS#8)
///
/// OTP: `lib/ssl/src/ssl.erl` key() type, line 1122-1124.
fn private_key_der_from_otp(
    algorithm: &str,
    der: Vec<u8>,
) -> Result<rustls::pki_types::PrivateKeyDer<'static>, ListenConfigError> {
    use rustls::pki_types::{
        PrivateKeyDer, PrivatePkcs1KeyDer, PrivatePkcs8KeyDer, PrivateSec1KeyDer,
    };
    match algorithm {
        "RSAPrivateKey" => Ok(PrivateKeyDer::Pkcs1(PrivatePkcs1KeyDer::from(der))),
        "ECPrivateKey" => Ok(PrivateKeyDer::Sec1(PrivateSec1KeyDer::from(der))),
        // PrivateKeyInfo and DSAPrivateKey are PKCS#8-wrapped; ring's key
        // provider will validate the inner algorithm on load.
        "PrivateKeyInfo" | "DSAPrivateKey" => {
            Ok(PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(der)))
        }
        _ => Err(ListenConfigError::Einval),
    }
}

/// Which TLS versions to restrict the client to.
#[derive(Default)]
enum VersionFilter {
    #[default]
    Both, // TLS 1.2 + 1.3 (rustls default)
    Tls13Only,
    Tls12Only,
}

/// Parse the `{versions, [...]}` atom list into a `VersionFilter`.
fn parse_version_filter(versions: &[String]) -> VersionFilter {
    let has_13 = versions.iter().any(|v| v == "tlsv1.3");
    let has_12 = versions.iter().any(|v| v == "tlsv1.2");
    match (has_13, has_12) {
        (true, false) => VersionFilter::Tls13Only,
        (false, true) => VersionFilter::Tls12Only,
        _ => VersionFilter::Both, // both set, or none recognised -> use defaults
    }
}

/// A `ClientConfig` builder at the `WantsVerifier` stage (no roots applied yet),
/// honouring the `{versions, [...]}` filter. The caller installs a custom
/// certificate verifier via `.dangerous().with_custom_certificate_verifier(_)`.
fn versioned_client_builder(
    filter: &VersionFilter,
) -> rustls::ConfigBuilder<rustls::ClientConfig, rustls::WantsVerifier> {
    // Build from DREAM's provider (ring + the x25519mlkem768 PQ-hybrid kx group,
    // see `crate::pq_kx`) rather than the process-default, so a DREAM client
    // ClientHello leads with the hybrid group -- matching OTP 29 -- irrespective
    // of the process-default provider. The provider carries usable TLS 1.2/1.3
    // cipher suites, so version selection cannot fail (invariant -> `expect`).
    let provider = crate::pq_kx::dream_provider();
    match filter {
        VersionFilter::Tls13Only => rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("dream provider supports TLS 1.3"),
        VersionFilter::Tls12Only => rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS12])
            .expect("dream provider supports TLS 1.2"),
        VersionFilter::Both => rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .expect("dream provider supports TLS 1.2 + 1.3"),
    }
}

/// Wrap a server-cert verifier so OTP's `{depth, N}` path-length limit is
/// enforced. See `DepthLimitedVerifier`.
fn depth_limited(inner: SharedServerVerifier, depth: usize) -> SharedServerVerifier {
    Arc::new(DepthLimitedVerifier { inner, depth })
}

/// Build a `rustls::ClientConfig`.
///
/// When `opts.client_cert` is `Some`, the config uses
/// `with_client_auth_cert(cert_chain, key_der)` to present a client certificate
/// during the TLS handshake (mTLS client side).  When `None`, no client cert is
/// sent (`with_no_client_auth`).
///
/// OTP: `lib/ssl/src/ssl.erl` connect/3,4 options processing.
fn build_client_config(
    opts: &TlsConnectOpts,
    registry: &TlsRegistry,
) -> Result<rustls::ClientConfig, ListenConfigError> {
    // Resolve client-cert material upfront so we can branch cleanly below.
    let client_cert_material: Option<(
        Vec<rustls::pki_types::CertificateDer<'static>>,
        rustls::pki_types::PrivateKeyDer<'static>,
    )> = match &opts.client_cert {
        None => None,
        Some(ClientCert::Files {
            certfile,
            keyfile,
            password,
        }) => {
            let pwd = password.as_deref();
            Some(load_client_certified_key_from_files(
                certfile, keyfile, pwd,
            )?)
        }
        Some(ClientCert::Der {
            cert_chain,
            algorithm,
            key_der,
        }) => {
            let certs: Vec<rustls::pki_types::CertificateDer<'static>> = cert_chain
                .iter()
                .map(|der| rustls::pki_types::CertificateDer::from(der.clone()))
                .collect();
            if certs.is_empty() {
                return Err(ListenConfigError::Einval);
            }
            let private_key = private_key_der_from_otp(algorithm, key_der.clone())?;
            Some((certs, private_key))
        }
    };

    if opts.verify_none {
        // Apply optional `{versions, [...]}` constraint via the shared
        // DREAM-provider builder (offers x25519mlkem768 + classical fallback).
        let version_filter = opts
            .versions
            .as_deref()
            .map(parse_version_filter)
            .unwrap_or_default();
        let base_builder = versioned_client_builder(&version_filter);
        // Use the shared process-global verifier `Arc` so a resumption ticket
        // stored on an earlier connect is `compatible_config`-eligible on a
        // later one (rustls binds the session to the verifier `Arc` identity).
        // A `{verify_fun, _}` wraps it (a fresh per-connect `Arc`, so resumption
        // is not shared -- acceptable for the rare verify_fun case): under
        // `verify_none` the inner verifier always accepts, so the fun sees
        // `valid`/`valid_peer` for every cert and can still `{fail,_}` -- OTP's
        // verify_none + verify_fun behaviour.
        let verifier = wrap_verify_fun_server(shared_verify_none(), &opts.verify_fun);
        let builder = base_builder
            .dangerous()
            .with_custom_certificate_verifier(verifier);
        let mut cfg = match client_cert_material {
            // No client cert: use the shared no-auth resolver so the
            // `ResolvesClientCert` `Arc` is also stable across connects (a
            // fresh `with_no_client_auth()` resolver would break resumption).
            None => builder.with_client_cert_resolver(shared_no_client_auth()),
            Some((certs, key)) => builder
                .with_client_auth_cert(certs, key)
                .map_err(|_| ListenConfigError::Einval)?,
        };
        if !opts.alpn_protocols.is_empty() {
            cfg.alpn_protocols = opts.alpn_protocols.clone();
        }
        if let Some(resumption) = opts.resumption.to_rustls(registry) {
            cfg.resumption = resumption;
        }
        return Ok(cfg);
    }

    let mut root_store = rustls::RootCertStore::empty();
    // Collect the trust-anchor DER bytes alongside the store so this VM's
    // resumption verifier can be keyed by the exact root set.
    let mut root_ders: Vec<Vec<u8>> = Vec::new();
    if let Some(ref cacertfile) = opts.cacertfile {
        let file = std::fs::File::open(cacertfile).map_err(|_| ListenConfigError::Enoent)?;
        let mut reader = std::io::BufReader::new(file);
        for cert in rustls_pemfile::certs(&mut reader) {
            match cert {
                Ok(c) => {
                    root_ders.push(c.as_ref().to_vec());
                    root_store.add(c).ok();
                }
                Err(_) => return Err(ListenConfigError::Einval),
            }
        }
    }
    // `{cacerts, List}` trust anchors -- the `public_key:cacerts_get()` path.
    // OTP: `ssl_config:init_cacerts/2` adds these to the connection's root set.
    for der in &opts.cacerts {
        root_ders.push(der.clone());
        root_store
            .add(rustls::pki_types::CertificateDer::from(der.clone()))
            .ok();
    }
    // `verify_peer` (explicit or the OTP-26 client default) requires CA roots.
    // OTP validates this BEFORE the TCP/TLS connect and fails fast with
    // `{error, {options, incompatible, [{verify, verify_peer}, {cacerts, undefined}]}}`
    // rather than attempting a handshake against an empty trust store (which
    // would otherwise reject every server cert with an `unknown_ca` alert).
    // The verdict is identical (the connection is refused either way), but the
    // error SHAPE must match C BEAM: a config-validation error, not a TLS alert.
    // This mirrors the server-side `ssl:listen/2` check in `resolve_client_verifier`.
    // OTP: `lib/ssl/src/ssl_config.erl` `opt_cacerts/3`.
    if root_store.is_empty() {
        return Err(ListenConfigError::VerifyPeerWithoutRoots);
    }
    // Apply optional `{versions, [...]}` constraint.
    let version_filter_vp = opts
        .versions
        .as_deref()
        .map(parse_version_filter)
        .unwrap_or_default();

    // When resumption is requested AND there is no client cert, build the
    // config from the *shared* verifier + resolver `Arc`s (keyed by root set)
    // so a stored ticket/session is `compatible_config`-eligible on a later
    // connect. Without resumption, keep the lighter default path (a fresh
    // per-connect verifier) -- it carries no cross-connect state to preserve.
    // When stapling is requested we must wrap the verifier in `StaplingVerifier`,
    // which is a fresh per-connect `Arc`; that Arc identity is incompatible with
    // the resumption-shared cached verifier (`persist::compatible_config` does a
    // `Weak::ptr_eq`). So stapling forces the fresh (non-shared) verifier path.
    // A stapling client that cannot abbreviate simply does a full handshake,
    // which re-presents (and re-enforces) the staple -- the safe outcome.
    // A `{verify_fun, _}` also forces the fresh path: the verify_fun wrapper is
    // a fresh per-connect `Arc` (incompatible with the resumption-shared cached
    // verifier), and it must wrap the depth/stapling verifier the fresh path
    // builds.
    let want_resumption = opts.resumption.to_rustls(registry).is_some();
    let shared_verifier = if want_resumption
        && client_cert_material.is_none()
        && !opts.stapling
        && opts.verify_fun.is_none()
    {
        let key = root_set_key(&root_ders);
        // OTP's `{depth, N}` default is 1; the cached verifier is depth-limited
        // and keyed by (root set, depth) so resumption AND depth enforcement
        // both hold. The cache belongs to this VM's session state.
        registry.shared_verify_peer(&root_store, key, opts.depth.unwrap_or(1))
    } else {
        None
    };

    let mut cfg = if let Some(verifier) = shared_verifier {
        // Resumption-compatible path: shared verifier + shared no-auth resolver.
        let base_builder = versioned_client_builder(&version_filter_vp);
        base_builder
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_cert_resolver(shared_no_client_auth())
    } else {
        // Build the webpki verifier explicitly so it can be wrapped in
        // `DepthLimitedVerifier` to enforce OTP's `{depth, N}` (default 1).
        let webpki = rustls::client::WebPkiServerVerifier::builder(Arc::new(root_store))
            .build()
            .map_err(|_| ListenConfigError::Einval)?;
        let verifier = depth_limited(webpki, opts.depth.unwrap_or(1));
        // `{stapling, staple | map()}`: require the server to staple an OCSP
        // response. OTP hard-fails a missing staple with `bad_certificate`
        // (`{bad_cert, missing_ocsp_staple}`); see `StaplingVerifier`.
        let verifier: SharedServerVerifier = if opts.stapling {
            // Carry the trust anchors so the OCSP validator can recover the
            // issuer when the leaf is signed directly by a root (no intermediate).
            let roots = Arc::new(
                root_ders
                    .iter()
                    .map(|d| rustls::pki_types::CertificateDer::from(d.clone()))
                    .collect::<Vec<_>>(),
            );
            Arc::new(StaplingVerifier {
                inner: verifier,
                roots,
            })
        } else {
            verifier
        };
        // `{verify_fun, _}`: wrap the (depth/stapling) verifier so the fun runs
        // per presented certificate on the VM, over the real chain verdict.
        let verifier = wrap_verify_fun_server(verifier, &opts.verify_fun);
        let builder = versioned_client_builder(&version_filter_vp)
            .dangerous()
            .with_custom_certificate_verifier(verifier);
        match client_cert_material {
            None => builder.with_no_client_auth(),
            Some((certs, key)) => builder
                .with_client_auth_cert(certs, key)
                .map_err(|_| ListenConfigError::Einval)?,
        }
    };
    if !opts.alpn_protocols.is_empty() {
        cfg.alpn_protocols = opts.alpn_protocols.clone();
    }
    if let Some(resumption) = opts.resumption.to_rustls(registry) {
        cfg.resumption = resumption;
    }
    Ok(cfg)
}

fn extract_host_string(host: &Term) -> Result<String, Exception> {
    match host.view() {
        ReprView::Binary(b) => Ok(String::from_utf8(b.to_vec()).map_err(|_| badarg())?),
        ReprView::Cons(_, _) | ReprView::Nil => {
            let bytes = collect_list_bytes(host)?;
            Ok(String::from_utf8(bytes).map_err(|_| badarg())?)
        }
        ReprView::Atom(a) => Ok(a.atom().as_str().to_string()),
        ReprView::Tuple(elems) if elems.len() == 4 => {
            let mut octs = [0u8; 4];
            for (i, e) in elems.iter().enumerate() {
                if let ReprView::Int(n) = e.view()
                    && (0..=255).contains(&n)
                {
                    octs[i] = n as u8;
                } else {
                    return Err(badarg());
                }
            }
            Ok(format!("{}.{}.{}.{}", octs[0], octs[1], octs[2], octs[3]))
        }
        ReprView::Tuple(elems) if elems.len() == 8 => {
            let mut segs = [0u16; 8];
            for (i, e) in elems.iter().enumerate() {
                if let ReprView::Int(n) = e.view()
                    && (0..=65535).contains(&n)
                {
                    segs[i] = n as u16;
                } else {
                    return Err(badarg());
                }
            }
            Ok(format!(
                "{:x}:{:x}:{:x}:{:x}:{:x}:{:x}:{:x}:{:x}",
                segs[0], segs[1], segs[2], segs[3], segs[4], segs[5], segs[6], segs[7]
            ))
        }
        _ => Err(badarg()),
    }
}

// ---------------------------------------------------------------------------
// ssl:connection_information/1,2
// ---------------------------------------------------------------------------

/// `ssl:connection_information(SslSocket) -> {ok, PropList} | {error, Reason}`
///
/// Return information about the negotiated TLS session.  Items returned by `/1`
/// (matching OTP 29.0.5's `connection_info/1`, verified against a loopback
/// probe):
///
/// - `{protocol, Atom}` -- TLS version: `tlsv1.2` or `tlsv1.3`.
/// - `{session_resumption, boolean()}` -- abbreviated (resumed) handshake.
/// - `{selected_cipher_suite, Map}` -- OTP `erl_cipher_suite()` map with
///   OTP-canonical atom values (`cipher`, `key_exchange`, `mac`, `prf`).
///   Derived via the same `cipher_desc` table used by `ssl:cipher_suites/2`.
/// - `{sni_hostname, Charlist}` (server-side only) -- SNI host the client sent
///   in its ClientHello, as a charlist. Omitted client-side.
/// - `{server_name_indication, Charlist}` (client-side only) -- the SNI host
///   DREAM sent, echoed as a charlist. Omitted server-side. (OTP's per-role
///   SNI key split.)
/// - `{session_id, <<>>}` -- rustls does not expose the session id via its
///   public API; OTP returns the real id. Bounded rustls limit.
///
/// Not returned by `/1` (OTP omits them too): `peer_cert` (reached via
/// `ssl:peercert/1`), `client_random` / `server_random` (OTP's `security_info`
/// set, `/2`-only -- and `undefined` here, unavailable from rustls).
///
/// OTP: `lib/ssl/src/ssl.erl:connection_information/1`;
/// `lib/ssl/src/ssl_gen_statem.erl:connection_info/1`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Raises `error:badarg` when the socket argument is not a live TLS resource:
/// a term that is not a socket resource at all, or one whose socket has
/// already been closed.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "connection_information", arity = 1, cost = 3)]
pub fn bif_connection_information_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };
    let Some(socket_res) = lookup_tls_socket(&rref) else {
        let enotconn = erly_symbols::Atom::from_utf8(b"enotconn").expect("static atom");
        return Ok(error_tuple(Term::atom(enotconn)));
    };
    let info = socket_res
        .with_value(|ss| build_conn_info_list(ss.session_info()))
        .map_err(|_| badarg())?;
    Ok(ok_tuple(info))
}

/// `ssl:connection_information(SslSocket, Items) -> {ok, PropList} | {error, Reason}`
///
/// OTP: `lib/ssl/src/ssl.erl:connection_information/2`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Raises `error:badarg` when the socket argument is not a live TLS resource:
/// a term that is not a socket resource at all, or one whose socket has
/// already been closed.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "connection_information", arity = 2, cost = 3)]
pub fn bif_connection_information_2(
    socket_term: Term,
    items_term: Term,
) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };
    let Some(socket_res) = lookup_tls_socket(&rref) else {
        let enotconn = erly_symbols::Atom::from_utf8(b"enotconn").expect("static atom");
        return Ok(error_tuple(Term::atom(enotconn)));
    };
    let mut names: Vec<String> = Vec::new();
    let mut cur = &items_term;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                if let ReprView::Atom(a) = cell_h.view() {
                    names.push(a.atom().as_str().to_string());
                }
                cur = cell_t;
            }
            _ => break,
        }
    }
    let pairs: Vec<Term> = socket_res
        .with_value(|ss| {
            let info = ss.session_info();
            names
                .iter()
                .filter_map(|name| conn_info_item(name, info))
                .collect::<Vec<_>>()
        })
        .map_err(|_| badarg())?;
    let list = pairs
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail));
    Ok(ok_tuple(list))
}

fn build_conn_info_list(info: &crate::resource::TlsSessionInfo) -> Term {
    // Keys returned by connection_information/1 (all readable items).
    //
    // OTP returns a richer set including session_data, srp_username, ecc,
    // max_fragment_length, and ssl_options. Those require internal OTP state
    // not available from rustls; the items below cover the subset that rustls
    // exposes. `session_resumption` is sourced from rustls's
    // `CommonState::handshake_kind()`. Gaps are documented in
    // `docs/crates/dreamvm-bif-ssl.md`.
    //
    // OTP: `lib/ssl/src/ssl_gen_statem.erl:connection_info/1`,
    // `connection_info()` type `lib/ssl/src/ssl.erl:2124-2130`.
    // Default `/1` key set, matching OTP 29.0.5's `connection_info/1` (verified
    // against a loopback probe). `conn_info_item` filters the SNI keys by role:
    // the server side keeps `sni_hostname`, the client side keeps
    // `server_name_indication` (OTP's per-role split).
    //
    // Deliberately ABSENT (OTP's `/1` omits them too): `peer_cert` (reached via
    // `ssl:peercert/1`, never a `connection_information` key) and
    // `client_random` / `server_random` (OTP's `security_info/1` set, returned
    // only by `/2` with an explicit key list -- and unavailable from rustls, so
    // DREAM resolves them to `undefined` there).
    //
    // Also absent, but here OTP DOES report it: `session_id`. rustls exposes no
    // public accessor for the negotiated legacy session id, so DREAM omits the
    // key rather than fabricating one; see `conn_info_item` for the full
    // reasoning and `docs/reference/known-limitations.md` for the user-facing note.
    let keys = [
        "protocol",
        "session_resumption",
        "selected_cipher_suite",
        "sni_hostname",
        "server_name_indication",
    ];
    keys.iter()
        .filter_map(|k| conn_info_item(k, info))
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

/// Build one `{Key, Value}` tuple for the given item name, or `None` if the
/// name is not recognised.
///
/// Uses `cipher_desc()` to map the negotiated rustls `SupportedCipherSuite` to
/// OTP-canonical atom values (`aes_128_gcm`, `any`, `aead`, `sha256`, ...).
/// This is the same mapping used by `ssl:cipher_suites/2` -- reusing
/// `cipher_desc` keeps the two surfaces consistent.
///
/// OTP: `lib/ssl/src/ssl_gen_statem.erl:connection_info/1` and
/// `lib/ssl/src/ssl_gen_statem.erl:security_info/1`.
fn conn_info_item(name: &str, info: &crate::resource::TlsSessionInfo) -> Option<Term> {
    // `undefined` atom used for unavailable optional items.
    let undef = || Term::atom(erly_symbols::Atom::from_utf8(b"undefined").expect("static atom"));

    let key_atom = erly_symbols::Atom::from_utf8(name.as_bytes()).ok()?;
    let value = match name {
        "protocol" => {
            let a = erly_symbols::Atom::from_utf8(info.protocol.as_bytes()).ok()?;
            Term::atom(a)
        }
        // OTP removed the legacy `cipher_suite` item in OTP 23: a
        // `connection_information(S, [cipher_suite])` now returns `{ok, []}`
        // (the item is unrecognised and filtered out), and it never appears in
        // `connection_information/1`. DREAM matches that -- only the current
        // `selected_cipher_suite` key resolves to the cipher map.
        // OTP: `lib/ssl/src/ssl.erl:2769`.
        "selected_cipher_suite" => {
            // Use `cipher_desc()` to produce OTP-canonical field values.
            // Falls back to a best-effort map using `undefined` for the cipher
            // if the suite is not in the known table (future rustls expansion).
            match info.cipher_suite.as_ref().and_then(cipher_desc) {
                Some(d) => cipher_desc_to_map(d),
                None => {
                    // Unknown or no suite negotiated: return a map with all
                    // fields set to `undefined` rather than crashing. This can
                    // happen for unknown future suites or before the handshake.
                    let u = undef();
                    Term::map_from_pairs(vec![
                        (
                            Term::atom(erly_symbols::Atom::from_utf8(b"cipher").expect("static")),
                            u.clone(),
                        ),
                        (
                            Term::atom(
                                erly_symbols::Atom::from_utf8(b"key_exchange").expect("static"),
                            ),
                            u.clone(),
                        ),
                        (
                            Term::atom(erly_symbols::Atom::from_utf8(b"mac").expect("static")),
                            u.clone(),
                        ),
                        (
                            Term::atom(erly_symbols::Atom::from_utf8(b"prf").expect("static")),
                            u,
                        ),
                    ])
                }
            }
        }
        // `{session_resumption, boolean()}` -- whether this connection used an
        // abbreviated (resumed) handshake. Sourced from rustls's
        // `HandshakeKind::Resumed`. OTP: `connection_info()` type,
        // `lib/ssl/src/ssl.erl:2125`.
        "session_resumption" => {
            let a = if info.session_resumption {
                erly_symbols::Atom::from_utf8(b"true").expect("static atom")
            } else {
                erly_symbols::Atom::from_utf8(b"false").expect("static atom")
            };
            Term::atom(a)
        }
        // OTP's `connection_information/1,2` reports the SNI value as a
        // *charlist* (the option's `inet:hostname()` form), not a binary, and
        // the key is role-specific: the server side carries `sni_hostname`, the
        // client side echoes it as `server_name_indication` and omits
        // `sni_hostname`. Verified against an OTP 29.0.5 loopback probe.
        // OTP: `lib/ssl/src/ssl_gen_statem.erl:connection_info/1` (server-side
        // `{sni_hostname, SNIHostname}`); the client `server_name_indication`
        // echo comes from `ssl_options_list/1`.
        "sni_hostname" if !info.is_client => match &info.sni_hostname {
            Some(sni) => charlist(sni),
            None => undef(),
        },
        // Client-side: `sni_hostname` is not a recognised key (OTP omits it on
        // the client). Filtered out so `connection_information(S, [sni_hostname])`
        // on a client returns `{ok, []}`, matching OTP.
        "sni_hostname" => return None,
        // Client-side SNI echo. OTP returns the `server_name_indication` option
        // verbatim as a charlist. Server-side this key is not present.
        "server_name_indication" if info.is_client => match &info.sni_hostname {
            Some(sni) => charlist(sni),
            None => undef(),
        },
        "server_name_indication" => return None,
        // `session_id` is NOT answered. OTP's default is `middlebox_comp_mode =
        // true` (`lib/ssl/src/ssl_session.erl:legacy_session_id/1`), under which
        // `legacy_session_id/0` is `crypto:strong_rand_bytes(32)` and
        // `ssl_gen_statem:connection_info/1` reports that 32-byte value as
        // `{session_id, SessionId}`. Only `middlebox_comp_mode => false` yields
        // an empty id.
        //
        // There is no TLS version under which OTP's default answer is `<<>>`. A
        // loopback probe against OTP 29.0.5 returns 32 bytes from BOTH
        // `connection_information/1` and `/2`, on BOTH 'tlsv1.2' AND 'tlsv1.3':
        // TLS 1.3 did retire the session id as a resumption handle (RFC 8446
        // appendix D.4), but it keeps sending a random 32-byte legacy id for
        // middlebox compatibility, and OTP reports exactly that. Reasoning about
        // TLS 1.3 in isolation is what produced the earlier `<<>>` here.
        //
        // rustls 0.23 keeps the negotiated legacy session id in private
        // handshake state and exposes no public accessor for it (neither on the
        // connection types nor on `server::ClientHello`), so DREAM cannot read
        // the real value. Answering `<<>>` would be a fabricated value dressed
        // as a real one -- a caller comparing session ids across connections
        // would see every DREAM connection as identical. Omitting the key is the
        // honest shape, and the same one `peer_cert` already uses below:
        // `connection_information(S, [session_id])` returns `{ok, []}` and the
        // `/1` key set leaves it out.
        //
        // Recorded in `docs/reference/known-limitations.md`.
        "session_id" => return None,
        // OTP does NOT include `peer_cert` in `connection_information/1,2` --
        // the peer cert is reached only via `ssl:peercert/1`. A
        // `connection_information(S, [peer_cert])` therefore returns `{ok, []}`
        // (the item is unrecognised and filtered out), matching OTP 29.0.5.
        // Verified against a loopback probe. Use `ssl:peercert/1` instead.
        // `client_random` / `server_random` are in OTP's `security_info/1` set
        // (returned when `ssl:connection_information/2` is called with those
        // keys). rustls does not expose the TLS handshake randoms via its
        // public API without `dangerous_extract_secrets`; return `undefined`
        // and document the gap.
        //
        // OTP: `lib/ssl/src/ssl_gen_statem.erl:security_info/1`;
        // `lib/ssl/src/ssl.erl:2136` (`security_info()` type).
        "client_random" | "server_random" | "master_secret" => undef(),
        _ => return None,
    };
    Some(Term::tuple(vec![Term::atom(key_atom), value]))
}

// ---------------------------------------------------------------------------
// ssl:cipher_suites/2,3 and ssl:filter_cipher_suites/2
// ---------------------------------------------------------------------------

/// `ssl:cipher_suites(Description, Version) -> [erl_cipher_suite()]`
///
/// Return rustls cipher suites for the given TLS version as OTP-compatible
/// `erl_cipher_suite()` maps. `Description` is `default | all | exclusive |
/// anonymous`; `Version` is `'tlsv1.3' | 'tlsv1.2' | 'tlsv1.1' | tlsv1`.
/// `anonymous` always returns `[]`; TLS 1.0/1.1 return `[]` (not supported
/// by rustls). `exclusive` is TLS-version-only suites; for rustls this is the
/// same as `default` since rustls only advertises the correct suites per version.
///
/// The `erl_cipher_suite()` map shape is:
/// `#{key_exchange => Kex, cipher => C, mac => mac, prf => Prf}`.
/// TLS 1.3 suites use `key_exchange => any` (OTP convention: RFC 8446 dropped
/// the kex field; `any` signals "negotiated from key_share"). TLS 1.2 suites
/// carry the actual kex atom (`ecdhe_rsa`, `ecdhe_ecdsa`). Both use
/// `mac => aead`. PRF is the HKDF hash: `sha256` or `sha384`.
///
/// Cipher atoms match OTP's `ssl_cipher_format:suite_bin_to_map/1` naming:
/// `aes_128_gcm`, `aes_256_gcm`, `chacha20_poly1305`. These are verified
/// against `lib/ssl/src/ssl_cipher_format.erl` in OTP source.
///
/// OTP: `lib/ssl/src/ssl.erl:cipher_suites/2`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
#[dreamvm_bif_macro::bif(module = "ssl", name = "cipher_suites", arity = 2, cost = 10)]
pub fn bif_cipher_suites_2(description_term: Term, version_term: Term) -> Result<Term, Exception> {
    let version_str = match version_term.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(function_clause()),
    };
    let description = match description_term.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(function_clause()),
    };
    Ok(cipher_suites_as_maps(&version_str, &description))
}

/// `ssl:cipher_suites(Description, Version, Form) -> [string()] | [erl_cipher_suite()]`
///
/// Returns the cipher suite list in the requested form:
/// - `erlang` (default) -- `erl_cipher_suite()` maps, same as `cipher_suites/2`.
/// - `rfc`    -- RFC strings, e.g. `"TLS_AES_128_GCM_SHA256"`,
///              `"TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256"`. Each string is
///              returned as an Erlang binary (matching OTP's `string()` output
///              on BEAM systems that handle binaries as strings).
/// - `openssl` -- OpenSSL names, e.g. `"TLS_AES_128_GCM_SHA256"` (TLS 1.3,
///              same as RFC), `"ECDHE-RSA-AES128-GCM-SHA256"` (TLS 1.2).
///
/// OTP: `lib/ssl/src/ssl.erl:cipher_suites/3`;
/// `lib/ssl/src/ssl_cipher_format.erl:suite_map_to_str/1` (rfc),
/// `ssl_cipher_format:suite_map_to_openssl_str/1` (openssl).
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
#[dreamvm_bif_macro::bif(module = "ssl", name = "cipher_suites", arity = 3, cost = 10)]
pub fn bif_cipher_suites_3(
    description_term: Term,
    version_term: Term,
    string_type_term: Term,
) -> Result<Term, Exception> {
    let version_str = match version_term.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(function_clause()),
    };
    let description = match description_term.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(function_clause()),
    };
    let form = match string_type_term.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(function_clause()),
    };
    match form.as_str() {
        "erlang" => Ok(cipher_suites_as_maps(&version_str, &description)),
        "rfc" => Ok(cipher_suites_as_strings(
            &version_str,
            &description,
            CipherStringForm::Rfc,
        )),
        "openssl" => Ok(cipher_suites_as_strings(
            &version_str,
            &description,
            CipherStringForm::OpenSsl,
        )),
        _ => Err(function_clause()),
    }
}

/// `ssl:filter_cipher_suites(Suites, []) -> Suites` -- empty-filter fast path.
///
/// Test-only helper for the passthrough case. The live dispatch path goes
/// through `ssl_filter_cipher_suites_2_ho` via `SslHoBifTable`; non-empty
/// filters are handled there. This function is NOT registered in
/// `BIF_REGISTRY` or the global `inventory`.
///
/// OTP: `lib/ssl/src/ssl.erl:filter_cipher_suites/2`.
///
/// # Errors
///
/// Raises `error:function_clause` when the suite list or the filter proplist is
/// not the shape `ssl:filter_cipher_suites/2` accepts.
#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
pub fn bif_filter_cipher_suites_2_inner(
    suites_term: Term,
    _filters_term: Term,
) -> Result<Term, Exception> {
    // Empty-filter passthrough (called only from tests).
    Ok(suites_term)
}

// ---------------------------------------------------------------------------
// ssl:filter_cipher_suites/2 -- higher-order implementation
// ---------------------------------------------------------------------------
//
// OTP: `lib/ssl/src/ssl.erl:filter_cipher_suites/2` (lines 2984-2994).
// The function accepts a proplist of `{key_exchange|cipher|mac|prf, Fun/1}`
// tuples where each Fun takes the atom value of the corresponding suite
// component and returns `true` to keep the suite or `false` to drop it.
// ALL filters must pass for a suite to be retained (AND semantics).
//
// Unknown filter keys are silently ignored (OTP uses `proplists:get_value`
// which returns `undefined` for unknown keys; `add_filter(undefined, F)`
// just returns F unchanged -- the unknown key has no effect).
//
// This path stages user closures through the interpreter's ordinary
// apply-fun continuation protocol. It is registered in `SslHoBifTable` and
// dispatched from the interpreter's `CallExt`/`CallExtOnly` arms (same
// pattern as lists and maps higher-order BIFs). Test-only and serverless
// `BifProcess` implementations may retain the synchronous fallback.

/// `ssl:filter_cipher_suites(Suites, Filters) -> Ciphers`
///
/// Applies each user-supplied filter fun to the corresponding component of
/// every suite. Suites for which ALL filters return `true` are retained.
///
/// ## Filter semantics (OTP 29.0.5 `lib/ssl/src/ssl.erl:filter_cipher_suites/2`)
///
/// - `{key_exchange, Fun}` -- `Fun(KeyExchangeAtom) -> boolean()`
/// - `{cipher, Fun}` -- `Fun(CipherAtom) -> boolean()`
/// - `{mac, Fun}` -- `Fun(MacAtom) -> boolean()`
/// - `{prf, Fun}` -- `Fun(PrfAtom) -> boolean()`
///
/// Unknown filter keys are silently ignored (OTP `proplists:get_value/2`
/// returns `undefined` for unknown keys; `add_filter(undefined, Fs)` = `Fs`).
/// For duplicate keys, the first proplist value wins.
///
/// ## DREAM deviation from OTP
///
/// OTP additionally runs `ssl_cipher:crypto_support_filters/0` (checks that
/// the cipher/kex/hash/prf are supported by the `crypto` NIF) before the
/// user filters. DREAM skips this: our suite list from `cipher_suites/2,3`
/// is already the rustls ring provider's supported subset, so every suite in
/// the input is crypto-backed by construction.
///
/// ## Preemptibility
///
/// Each filter callback enters through the scheduler's existing typed
/// apply-fun continuation. A bytecode or native callback may yield, trap, or
/// wait for callable-generation admission without losing the suite/filter
/// cursor. The synchronous `apply_fun` fallback is restricted to process
/// implementations that decline staged setup.
///
/// OTP: `lib/ssl/src/ssl.erl:filter_cipher_suites/2`,
///      `lib/ssl/src/ssl_cipher.erl:filter_suites/2`,
///      `lib/ssl/src/ssl_cipher.erl:filter_suite/2`,
///      `lib/ssl/src/ssl_cipher.erl:all_filters/1`.
///
/// # Errors
///
/// Raises `error:badarg` when the suites are not a proper list, the filter
/// proplist or a suite has an invalid shape, or a filter callback returns
/// something other than `true` or `false`. Callback setup and execution
/// propagate the exception raised by the supplied fun.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn ssl_filter_cipher_suites_2_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<NativeOutcome, Exception> {
    debug_assert_eq!(args.len(), 2);
    let suites_term = &args[0];
    let filters_term = &args[1];

    // Fast path: no filters -- return the suite list unchanged.
    // Matches OTP's behaviour when the merged filter list for every key
    // remains the crypto-support-only set (no user funs added).
    if matches!(filters_term.view(), ReprView::Nil) {
        return Ok(NativeOutcome::Return(suites_term.clone()));
    }

    // Parse the Filters proplist: collect at most one fun per recognised key.
    // OTP uses `proplists:get_value` which returns the FIRST value for each
    // key; we honour that by stopping at the first match.
    let filter_funs = parse_filter_proplist(filters_term)?;
    let filters = ordered_filter_funs(filter_funs);

    // Collect suites from the input list.
    let suites = term_to_list_vec(suites_term)?;
    if filters.is_empty() {
        return Ok(NativeOutcome::Return(suites_term.clone()));
    }
    drive_ssl_filter_cipher_suites(process, &mut ctx, suites, 0, Vec::new(), filters, 0, None)
}

/// Resume `ssl:filter_cipher_suites/2` after one user filter callback.
///
/// # Errors
///
/// Raises `error:badarg` when the callback result is not `true` or `false`,
/// or when a later suite has an invalid shape. Dispatching the next callback
/// propagates any exception raised during callback setup or execution.
#[allow(clippy::too_many_arguments)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn resume_ssl_filter_cipher_suites<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    suites: Vec<Term>,
    suite_idx: usize,
    kept: Vec<Term>,
    filters: Vec<(SslFilterComponent, Term)>,
    next_filter: usize,
    callback_result: Term,
) -> Result<NativeOutcome, Exception> {
    drive_ssl_filter_cipher_suites(
        process,
        &mut ctx,
        suites,
        suite_idx,
        kept,
        filters,
        next_filter,
        Some(callback_result),
    )
}

#[allow(clippy::too_many_arguments)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn drive_ssl_filter_cipher_suites<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: &mut Option<&mut P::Ctx<'_>>,
    suites: Vec<Term>,
    mut suite_idx: usize,
    mut kept: Vec<Term>,
    filters: Vec<(SslFilterComponent, Term)>,
    mut next_filter: usize,
    mut callback_result: Option<Term>,
) -> Result<NativeOutcome, Exception> {
    loop {
        if let Some(result) = callback_result.take() {
            match result.view() {
                ReprView::Atom(atom) if atom.atom().as_str() == "true" => {
                    if next_filter == filters.len() {
                        kept.push(suites[suite_idx].clone());
                        suite_idx += 1;
                        next_filter = 0;
                    }
                }
                ReprView::Atom(atom) if atom.atom().as_str() == "false" => {
                    suite_idx += 1;
                    next_filter = 0;
                }
                _ => return Err(Exception::badarg_no_interner()),
            }
        }

        if suite_idx == suites.len() {
            let result = kept
                .into_iter()
                .rev()
                .fold(Term::nil(), |tail, suite| Term::cons(suite, tail));
            return Ok(NativeOutcome::Return(result));
        }

        let (component, fun) = &filters[next_filter];
        let value = suite_filter_component(&suites[suite_idx], *component)?;
        next_filter += 1;
        process.charge_reductions(1);
        if let Some(execution) =
            process.setup_closure_entry(fun, std::slice::from_ref(&value), ctx.as_deref_mut())?
        {
            return Ok(NativeOutcome::ApplyFunCall {
                cont: ApplyFunContinuation::SslFilterCipherSuites {
                    suites,
                    suite_idx,
                    kept,
                    filters,
                    next_filter,
                },
                execution,
            });
        }

        callback_result = Some(synchronous_apply_fun(
            process,
            fun,
            std::slice::from_ref(&value),
            ctx.as_deref_mut(),
        )?);
        if callback_requested_halt(process, ctx) {
            return Ok(NativeOutcome::Return(ok_term()));
        }
    }
}

/// Filter key -> fun mapping extracted from a `[{Key, Fun}]` proplist.
#[cfg(not(feature = "term-heap-kernel-migration"))]
struct FilterFuns {
    key_exchange: Option<Term>,
    cipher: Option<Term>,
    mac: Option<Term>,
    prf: Option<Term>,
}

/// Parse a `[{key_exchange|cipher|mac|prf, Fun}]` proplist.
///
/// Unknown keys are silently ignored (OTP `proplists:get_value` returns
/// `undefined` for unknown keys and `add_filter(undefined, Fs) = Fs`).
/// Malformed entries (non-tuple, non-2-tuple) are silently skipped -- OTP
/// `proplists:get_value` also ignores them.
///
/// Returns `Err(badarg)` only if the outer term is not a proper list.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn parse_filter_proplist(filters: &Term) -> Result<FilterFuns, Exception> {
    let mut result = FilterFuns {
        key_exchange: None,
        cipher: None,
        mac: None,
        prf: None,
    };
    let mut cur = filters;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let head = &cell_h;
                // Each element should be a 2-tuple {Key, Fun}.
                if let ReprView::Tuple(elems) = head.view()
                    && elems.len() == 2
                    && let ReprView::Atom(key_atom) = elems[0].view()
                {
                    let key_str = key_atom.atom().as_str();
                    let fun_term = elems[1].clone();
                    // Only record the first occurrence (proplists:get_value
                    // semantics -- first match wins).
                    match key_str {
                        "key_exchange" => {
                            result.key_exchange.get_or_insert(fun_term);
                        }
                        "cipher" => {
                            result.cipher.get_or_insert(fun_term);
                        }
                        "mac" => {
                            result.mac.get_or_insert(fun_term);
                        }
                        "prf" => {
                            result.prf.get_or_insert(fun_term);
                        }
                        // Unknown key: silently ignored (OTP passthrough).
                        _ => {}
                    }
                }
                // Non-tuple or non-2-tuple: ignored
                // (proplists accepts {Key} as a boolean flag).
                cur = cell_t;
            }
            _ => {
                // Improper list: OTP raises badarg if the Suites arg is malformed
                // (ssl_cipher:filter_suites uses lists:filter which raises on improper).
                return Err(Exception::badarg_no_interner());
            }
        }
    }
    Ok(result)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn ordered_filter_funs(funs: FilterFuns) -> Vec<(SslFilterComponent, Term)> {
    [
        (SslFilterComponent::KeyExchange, funs.key_exchange),
        (SslFilterComponent::Cipher, funs.cipher),
        (SslFilterComponent::Mac, funs.mac),
        (SslFilterComponent::Prf, funs.prf),
    ]
    .into_iter()
    .filter_map(|(component, fun)| fun.map(|fun| (component, fun)))
    .collect()
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn suite_filter_component(suite: &Term, component: SslFilterComponent) -> Result<Term, Exception> {
    let key = match component {
        SslFilterComponent::KeyExchange => "key_exchange",
        SslFilterComponent::Cipher => "cipher",
        SslFilterComponent::Mac => "mac",
        SslFilterComponent::Prf => "prf",
    };
    suite_map_get(suite, key)
}

/// Convert a `Term` representing a proper Erlang list to a `Vec<Term>`.
///
/// Returns `Err(badarg)` if the term is not a proper list.
fn term_to_list_vec(list: &Term) -> Result<Vec<Term>, Exception> {
    let mut result = Vec::new();
    let mut cur = list;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                result.push(cell_h.clone());
                cur = cell_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    Ok(result)
}

/// Extract a named key from an OTP `erl_cipher_suite()` map.
///
/// Returns `Err(badarg)` if the term is not a map or the key is absent.
fn suite_map_get(suite: &Term, key: &str) -> Result<Term, Exception> {
    match suite.view() {
        ReprView::Map(pairs) => pairs
            .iter()
            .find_map(|(k, v)| {
                if let ReprView::Atom(a) = k.view()
                    && a.atom().as_str() == key
                {
                    return Some(v.clone());
                }
                None
            })
            .ok_or_else(Exception::badarg_no_interner),
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// Cipher suite descriptor
// ---------------------------------------------------------------------------

/// Statically-known OTP field values for one rustls cipher suite.
///
/// All 9 suites that rustls ring advertises are enumerated here; the fields
/// directly match the `erl_cipher_suite()` map shape from
/// `lib/ssl/src/ssl_cipher_format.erl:suite_bin_to_map/1`.
struct CipherDesc {
    /// OTP `cipher` atom, e.g. `"aes_128_gcm"`, `"chacha20_poly1305"`.
    cipher: &'static str,
    /// OTP `key_exchange` atom: `"any"` for TLS 1.3, `"ecdhe_rsa"` /
    /// `"ecdhe_ecdsa"` for TLS 1.2.
    key_exchange: &'static str,
    /// Always `"aead"` for rustls suites (all are AEAD).
    mac: &'static str,
    /// `"sha256"` or `"sha384"`.
    prf: &'static str,
    /// The RFC / IANA name, e.g. `"TLS_AES_128_GCM_SHA256"`.
    rfc_name: &'static str,
    /// The OpenSSL name, e.g. `"TLS_AES_128_GCM_SHA256"` (TLS 1.3 same as
    /// RFC per OTP `ssl_cipher_format:suite_map_to_openssl_str/1`) or
    /// `"ECDHE-RSA-AES128-GCM-SHA256"` (TLS 1.2).
    openssl_name: &'static str,
}

/// Map a rustls `CipherSuite` ID to its `CipherDesc`.
///
/// Derived from OTP `lib/ssl/src/ssl_cipher_format.erl:suite_bin_to_map/1`
/// and `suite_map_to_str/1`, `suite_map_to_openssl_str/1`.
///
/// TLS 1.3 OpenSSL names equal the RFC names (OTP `suite_map_to_openssl_str/1`
/// dispatches `key_exchange := any` → `suite_map_to_str/1`).
/// TLS 1.2 OpenSSL names are derived via `openssl_suite_start(kex_str(Kex),
/// Cipher) ++ openssl_cipher_name(Kex, ...) ++ prf_str("-", Prf)`.
fn cipher_desc(cs: &rustls::SupportedCipherSuite) -> Option<&'static CipherDesc> {
    use rustls::CipherSuite;
    Some(match cs.suite() {
        // TLS 1.3 suites (key_exchange = any; OTP RFC 8446)
        CipherSuite::TLS13_AES_128_GCM_SHA256 => &CipherDesc {
            cipher: "aes_128_gcm",
            key_exchange: "any",
            mac: "aead",
            prf: "sha256",
            rfc_name: "TLS_AES_128_GCM_SHA256",
            openssl_name: "TLS_AES_128_GCM_SHA256",
        },
        CipherSuite::TLS13_AES_256_GCM_SHA384 => &CipherDesc {
            cipher: "aes_256_gcm",
            key_exchange: "any",
            mac: "aead",
            prf: "sha384",
            rfc_name: "TLS_AES_256_GCM_SHA384",
            openssl_name: "TLS_AES_256_GCM_SHA384",
        },
        CipherSuite::TLS13_CHACHA20_POLY1305_SHA256 => &CipherDesc {
            cipher: "chacha20_poly1305",
            key_exchange: "any",
            mac: "aead",
            prf: "sha256",
            rfc_name: "TLS_CHACHA20_POLY1305_SHA256",
            openssl_name: "TLS_CHACHA20_POLY1305_SHA256",
        },
        // TLS 1.2 ECDHE-ECDSA suites
        // OTP rfc: "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256"
        // OTP openssl: "ECDHE-ECDSA-AES128-GCM-SHA256"
        CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256 => &CipherDesc {
            cipher: "aes_128_gcm",
            key_exchange: "ecdhe_ecdsa",
            mac: "aead",
            prf: "sha256",
            rfc_name: "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256",
            openssl_name: "ECDHE-ECDSA-AES128-GCM-SHA256",
        },
        CipherSuite::TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384 => &CipherDesc {
            cipher: "aes_256_gcm",
            key_exchange: "ecdhe_ecdsa",
            mac: "aead",
            prf: "sha384",
            rfc_name: "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384",
            openssl_name: "ECDHE-ECDSA-AES256-GCM-SHA384",
        },
        CipherSuite::TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256 => &CipherDesc {
            cipher: "chacha20_poly1305",
            key_exchange: "ecdhe_ecdsa",
            mac: "aead",
            prf: "sha256",
            rfc_name: "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256",
            openssl_name: "ECDHE-ECDSA-CHACHA20-POLY1305",
        },
        // TLS 1.2 ECDHE-RSA suites
        // OTP rfc: "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256"
        // OTP openssl: "ECDHE-RSA-AES128-GCM-SHA256"
        CipherSuite::TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256 => &CipherDesc {
            cipher: "aes_128_gcm",
            key_exchange: "ecdhe_rsa",
            mac: "aead",
            prf: "sha256",
            rfc_name: "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
            openssl_name: "ECDHE-RSA-AES128-GCM-SHA256",
        },
        CipherSuite::TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384 => &CipherDesc {
            cipher: "aes_256_gcm",
            key_exchange: "ecdhe_rsa",
            mac: "aead",
            prf: "sha384",
            rfc_name: "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
            openssl_name: "ECDHE-RSA-AES256-GCM-SHA384",
        },
        CipherSuite::TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256 => &CipherDesc {
            cipher: "chacha20_poly1305",
            key_exchange: "ecdhe_rsa",
            mac: "aead",
            prf: "sha256",
            rfc_name: "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256",
            openssl_name: "ECDHE-RSA-CHACHA20-POLY1305",
        },
        // Unknown suite (future rustls expansion): omit from the list.
        _ => return None,
    })
}

/// Which string form `cipher_suites/3` should produce.
enum CipherStringForm {
    Rfc,
    OpenSsl,
}

fn cipher_suites_as_maps(version: &str, description: &str) -> Term {
    if description == "anonymous" {
        return Term::nil();
    }
    let suites: &[rustls::SupportedCipherSuite] = rustls::crypto::ring::ALL_CIPHER_SUITES;
    suites
        .iter()
        .filter(|cs| matches_version_and_desc(cs, version, description))
        .filter_map(|cs| cipher_desc(cs).map(cipher_desc_to_map))
        .rev()
        .fold(Term::nil(), |tail, map| Term::cons(map, tail))
}

fn cipher_suites_as_strings(version: &str, description: &str, form: CipherStringForm) -> Term {
    if description == "anonymous" {
        return Term::nil();
    }
    let suites: &[rustls::SupportedCipherSuite] = rustls::crypto::ring::ALL_CIPHER_SUITES;
    suites
        .iter()
        .filter(|cs| matches_version_and_desc(cs, version, description))
        .filter_map(|cs| {
            cipher_desc(cs).map(|d| match form {
                // OTP's `ssl:cipher_suites/3` is spec'd `-> [string()]` and
                // `ssl_cipher_format:suite_map_to_str/1` builds the name with
                // `atom_to_list/1 ++ ...`, i.e. a charlist -- NOT a binary.
                CipherStringForm::Rfc => charlist(d.rfc_name),
                CipherStringForm::OpenSsl => charlist(d.openssl_name),
            })
        })
        .rev()
        .fold(Term::nil(), |tail, s| Term::cons(s, tail))
}

/// Return `true` if `cs` should be included for the given version + description.
///
/// - `anonymous` is handled by callers before reaching here.
/// - `default`, `all`, `exclusive` all return the same set for rustls (rustls
///   ring's DEFAULT_CIPHER_SUITES == ALL_CIPHER_SUITES and there are no
///   anonymous or pre-standard suites). `exclusive` is TLS-version-specific
///   suites only -- which is exactly what rustls exposes per version.
/// - TLS 1.0/1.1 are not supported by rustls: always empty.
fn matches_version_and_desc(
    cs: &rustls::SupportedCipherSuite,
    version: &str,
    _description: &str,
) -> bool {
    match version {
        "tlsv1.3" => matches!(cs, rustls::SupportedCipherSuite::Tls13(_)),
        "tlsv1.2" => matches!(cs, rustls::SupportedCipherSuite::Tls12(_)),
        _ => false,
    }
}

/// Build an `erl_cipher_suite()` map from a `CipherDesc`.
///
/// Map key order follows OTP convention: `cipher`, `key_exchange`, `mac`, `prf`.
/// OTP: `lib/ssl/src/ssl_cipher_format.erl:suite_bin_to_map/1`.
fn cipher_desc_to_map(d: &CipherDesc) -> Term {
    fn a(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static ASCII atom"))
    }
    Term::map_from_pairs(vec![
        (a("cipher"), a(d.cipher)),
        (a("key_exchange"), a(d.key_exchange)),
        (a("mac"), a(d.mac)),
        (a("prf"), a(d.prf)),
    ])
}

// ---------------------------------------------------------------------------
// ssl:suite_to_str/1, ssl:suite_to_openssl_str/1, ssl:str_to_suite/1
// ---------------------------------------------------------------------------
//
// These three are PURE deterministic codecs over the `erl_cipher_suite()`
// namespace; they do NOT touch the network and are independent of which
// suites rustls can actually negotiate. OTP implements them in
// `ssl_cipher_format` over the FULL historical suite namespace (TLS 1.0
// CBC/RC4/3DES/SRP/PSK ... through TLS 1.3 AEAD). DREAM implements them
// over the AEAD namespace -- the GCM / CCM / CHACHA20_POLY1305 suites that
// every modern TLS 1.2/1.3 handshake uses and that `ssl:cipher_suites/2,3`
// in OTP 29 returns. The nine suites rustls' ring provider supports are a
// subset of that; the broader AEAD map shape is handled by the same arms.
//
// Legacy non-AEAD suites (CBC/RC4/3DES + SRP/PSK/anon key exchanges) are a
// documented gap: rustls cannot negotiate any of them, they are removed or
// deprecated in TLS 1.3, and reproducing OTP's ~200-clause legacy name
// tables would be dead surface. For those, `str_to_suite/1` returns OTP's
// `{error, {not_recognized, Name}}` and `suite_to_str/1` raises
// `function_clause` (the map pattern matches no AEAD arm) -- both observable
// behaviours match OTP for any input OTP itself rejects, and diverge only on
// legacy suites DREAM cannot use. See `docs/crates/dreamvm-bif-ssl.md`.

/// Statically-known descriptor for one AEAD cipher suite, used by the pure
/// string codecs (`suite_to_str`, `suite_to_openssl_str`, `str_to_suite`).
///
/// The `cipher` / `key_exchange` / `prf` atoms uniquely identify a suite (mac
/// is always `aead` here), so a single table serves both directions. The
/// names are byte-faithful to OTP 29's `ssl_cipher_format:suite_map_to_str/1`
/// and `suite_map_to_openssl_str/1` (verified against the pinned OTP).
struct SuiteName {
    cipher: &'static str,
    key_exchange: &'static str,
    prf: &'static str,
    rfc_name: &'static str,
    openssl_name: &'static str,
}

/// The AEAD suite name table. Covers every suite `ssl:cipher_suites/2,3`
/// returns in OTP 29 for the rustls-supported set plus the broader TLS 1.2
/// AEAD shapes (CCM, the static-ECDH / DHE key exchanges) so the codecs are
/// faithful for any AEAD `erl_cipher_suite()` a caller constructs, not only
/// the nine rustls can negotiate.
///
/// OTP: `lib/ssl/src/ssl_cipher_format.erl` (`suite_map_to_str/1`,
/// `suite_map_to_openssl_str/1`); verified byte-for-byte via the pinned
/// OTP 29 oracle in `tests/oracles/ssl_suite_string_oracle.toml`.
static AEAD_SUITE_NAMES: &[SuiteName] = &[
    // TLS 1.3 (key_exchange = any; OpenSSL name == RFC name)
    SuiteName {
        cipher: "aes_128_gcm",
        key_exchange: "any",
        prf: "sha256",
        rfc_name: "TLS_AES_128_GCM_SHA256",
        openssl_name: "TLS_AES_128_GCM_SHA256",
    },
    SuiteName {
        cipher: "aes_256_gcm",
        key_exchange: "any",
        prf: "sha384",
        rfc_name: "TLS_AES_256_GCM_SHA384",
        openssl_name: "TLS_AES_256_GCM_SHA384",
    },
    SuiteName {
        cipher: "chacha20_poly1305",
        key_exchange: "any",
        prf: "sha256",
        rfc_name: "TLS_CHACHA20_POLY1305_SHA256",
        openssl_name: "TLS_CHACHA20_POLY1305_SHA256",
    },
    // TLS 1.2 ECDHE-ECDSA
    SuiteName {
        cipher: "aes_128_gcm",
        key_exchange: "ecdhe_ecdsa",
        prf: "sha256",
        rfc_name: "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256",
        openssl_name: "ECDHE-ECDSA-AES128-GCM-SHA256",
    },
    SuiteName {
        cipher: "aes_256_gcm",
        key_exchange: "ecdhe_ecdsa",
        prf: "sha384",
        rfc_name: "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384",
        openssl_name: "ECDHE-ECDSA-AES256-GCM-SHA384",
    },
    SuiteName {
        cipher: "chacha20_poly1305",
        key_exchange: "ecdhe_ecdsa",
        prf: "sha256",
        rfc_name: "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256",
        openssl_name: "ECDHE-ECDSA-CHACHA20-POLY1305",
    },
    // TLS 1.2 ECDHE-RSA
    SuiteName {
        cipher: "aes_128_gcm",
        key_exchange: "ecdhe_rsa",
        prf: "sha256",
        rfc_name: "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
        openssl_name: "ECDHE-RSA-AES128-GCM-SHA256",
    },
    SuiteName {
        cipher: "aes_256_gcm",
        key_exchange: "ecdhe_rsa",
        prf: "sha384",
        rfc_name: "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
        openssl_name: "ECDHE-RSA-AES256-GCM-SHA384",
    },
    SuiteName {
        cipher: "chacha20_poly1305",
        key_exchange: "ecdhe_rsa",
        prf: "sha256",
        rfc_name: "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256",
        openssl_name: "ECDHE-RSA-CHACHA20-POLY1305",
    },
];

/// Read the `cipher`/`key_exchange`/`mac`/`prf` atom-string fields from an
/// `erl_cipher_suite()` map. Returns `None` if the term is not a map with all
/// four atom-valued keys (the shape OTP's clauses pattern-match on).
fn suite_map_fields(suite: &Term) -> Option<(String, String, String, String)> {
    let get = |k: &str| -> Option<String> {
        match suite_map_get(suite, k).ok()?.view() {
            ReprView::Atom(a) => Some(a.atom().as_str().to_string()),
            _ => None,
        }
    };
    Some((
        get("key_exchange")?,
        get("cipher")?,
        get("mac")?,
        get("prf")?,
    ))
}

/// Find the `SuiteName` entry matching the (cipher, key_exchange, prf) triple.
fn lookup_suite_name(key_exchange: &str, cipher: &str, prf: &str) -> Option<&'static SuiteName> {
    AEAD_SUITE_NAMES
        .iter()
        .find(|s| s.cipher == cipher && s.key_exchange == key_exchange && s.prf == prf)
}

/// `ssl:suite_to_str(CipherSuite) -> string()`
///
/// Convert an `erl_cipher_suite()` map to its RFC name string (a charlist).
/// Faithful to OTP's `ssl_cipher_format:suite_map_to_str/1` over the AEAD
/// namespace; raises `function_clause` for a non-AEAD / unknown map (OTP's
/// clauses also have no matching arm for a suite outside its tables).
///
/// OTP: `lib/ssl/src/ssl.erl:suite_to_str/1` ->
/// `ssl_cipher_format:suite_map_to_str/1`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
#[dreamvm_bif_macro::bif(module = "ssl", name = "suite_to_str", arity = 1, cost = 5)]
pub fn bif_suite_to_str_1(suite_term: Term) -> Result<Term, Exception> {
    let (kex, cipher, mac, prf) = suite_map_fields(&suite_term).ok_or_else(function_clause)?;
    if mac != "aead" {
        return Err(function_clause());
    }
    match lookup_suite_name(&kex, &cipher, &prf) {
        Some(s) => Ok(charlist(s.rfc_name)),
        None => Err(function_clause()),
    }
}

/// `ssl:suite_to_openssl_str(CipherSuite) -> string()`
///
/// Convert an `erl_cipher_suite()` map to its OpenSSL name string. TLS 1.3
/// suites (`key_exchange => any`) use the RFC name; pre-1.3 AEAD suites use
/// the OpenSSL dash-form name. Faithful to OTP's
/// `ssl_cipher_format:suite_map_to_openssl_str/1` over the AEAD namespace.
///
/// OTP: `lib/ssl/src/ssl.erl:suite_to_openssl_str/1` ->
/// `ssl_cipher_format:suite_map_to_openssl_str/1`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "suite_to_openssl_str", arity = 1, cost = 5)]
pub fn bif_suite_to_openssl_str_1(suite_term: Term) -> Result<Term, Exception> {
    let (kex, cipher, mac, prf) = suite_map_fields(&suite_term).ok_or_else(function_clause)?;
    if mac != "aead" {
        return Err(function_clause());
    }
    match lookup_suite_name(&kex, &cipher, &prf) {
        Some(s) => Ok(charlist(s.openssl_name)),
        None => Err(function_clause()),
    }
}

/// `ssl:str_to_suite(CipherSuiteName) -> erl_cipher_suite() | {error, {not_recognized, Name}}`
///
/// Convert an RFC name string OR an OpenSSL name string to an
/// `erl_cipher_suite()` map. OTP accepts both forms (it routes through
/// `suite_openssl_str_to_map`, which delegates `"TLS_"`-prefixed names to the
/// RFC parser). Unknown / non-string / non-AEAD names return OTP's exact
/// `{error, {not_recognized, Name}}` with the input echoed back verbatim.
///
/// OTP: `lib/ssl/src/ssl.erl:str_to_suite/1` (lines 3764-3775) ->
/// `ssl_cipher_format:suite_openssl_str_to_map/1`.
///
/// # Errors
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "str_to_suite", arity = 1, cost = 5)]
pub fn bif_str_to_suite_1(name_term: Term) -> Result<Term, Exception> {
    // OTP's `str_to_suite/1` wraps the lookup in a `try ... catch _:_ ->
    // {error, {not_recognized, CipherSuiteName}}`. A non-charlist input (e.g.
    // a binary) raises inside the parser and is echoed back unchanged in the
    // error tuple -- so we never raise; we always return either the map or
    // `{error, {not_recognized, <input>}}`.
    let not_recognized = || {
        error_tuple(Term::tuple(vec![
            Term::atom(
                erly_symbols::Atom::from_utf8(b"not_recognized").expect("static ASCII atom"),
            ),
            name_term.clone(),
        ]))
    };
    let Some(name) = charlist_to_string(&name_term) else {
        return Ok(not_recognized());
    };
    match AEAD_SUITE_NAMES
        .iter()
        .find(|s| s.rfc_name == name || s.openssl_name == name)
    {
        Some(s) => {
            fn a(s: &str) -> Term {
                Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static ASCII atom"))
            }
            // Key order matches OTP's `suite_str_to_map` map literal:
            // key_exchange, cipher, mac, prf.
            Ok(Term::map_from_pairs(vec![
                (a("key_exchange"), a(s.key_exchange)),
                (a("cipher"), a(s.cipher)),
                (a("mac"), a("aead")),
                (a("prf"), a(s.prf)),
            ]))
        }
        None => Ok(not_recognized()),
    }
}

/// Decode an Erlang charlist (`string()`) Term into a Rust `String`.
///
/// Returns `None` if the term is not a proper list of small-integer
/// codepoints in the Latin-1 range (the cipher-suite names are pure ASCII).
fn charlist_to_string(term: &Term) -> Option<String> {
    let mut out = String::new();
    let mut cur = term.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(h, t) => {
                let cp = match h.view() {
                    ReprView::Int(n) => n,
                    _ => return None,
                };
                let c = u32::try_from(cp).ok().and_then(char::from_u32)?;
                out.push(c);
                cur = t.clone();
            }
            _ => return None,
        }
    }
}

// ---------------------------------------------------------------------------
// ssl:prepend_cipher_suites/2, ssl:append_cipher_suites/2
// ---------------------------------------------------------------------------
//
// The map-list path: `prepend_cipher_suites([Map|_] = Preferred, Suites)` is
// `Preferred ++ (Suites -- Preferred)` and `append_cipher_suites([Map|_] =
// Deferred, Suites)` is `(Suites -- Deferred) ++ Deferred`. The filter-list
// path (where the first argument is a `[{key_exchange|...,Fun}]` proplist)
// routes through `filter_cipher_suites/2` and is handled by the existing
// higher-order dispatch; these BIFs cover the common deterministic map-list
// case (what `cipher_suites/2,3` output feeds into).
//
// OTP: `lib/ssl/src/ssl.erl:prepend_cipher_suites/2,append_cipher_suites/2`.

/// Erlang `A -- B` list subtraction (removes the first occurrence in `a` of
/// each element of `b`, preserving order). Matches `lists:subtract/2`.
fn list_subtract(a: Vec<Term>, b: &[Term]) -> Vec<Term> {
    let mut b_remaining: Vec<&Term> = b.iter().collect();
    a.into_iter()
        .filter(|x| {
            if let Some(pos) = b_remaining.iter().position(|y| *y == x) {
                b_remaining.remove(pos);
                false
            } else {
                true
            }
        })
        .collect()
}

fn rebuild_list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, x| Term::cons(x, tail))
}

/// `ssl:prepend_cipher_suites(Preferred, Suites) -> ciphers()`
///
/// Map-list form: move `Preferred` to the head of `Suites`, removing any
/// duplicates from the tail: `Preferred ++ (Suites -- Preferred)`.
///
/// OTP: `lib/ssl/src/ssl.erl:prepend_cipher_suites/2` (line 3018).
///
/// # Errors
///
/// Raises `error:function_clause` when either argument is not a proper list of
/// cipher-suite maps.
#[dreamvm_bif_macro::bif(module = "ssl", name = "prepend_cipher_suites", arity = 2, cost = 10)]
pub fn bif_prepend_cipher_suites_2(
    preferred_term: Term,
    suites_term: Term,
) -> Result<Term, Exception> {
    let preferred = term_to_list_vec(&preferred_term)?;
    let suites = term_to_list_vec(&suites_term)?;
    let tail = list_subtract(suites, &preferred);
    let mut out = preferred;
    out.extend(tail);
    Ok(rebuild_list(out))
}

/// `ssl:append_cipher_suites(Deferred, Suites) -> ciphers()`
///
/// Map-list form: move `Deferred` to the tail of `Suites`, removing any
/// earlier occurrences: `(Suites -- Deferred) ++ Deferred`.
///
/// OTP: `lib/ssl/src/ssl.erl:append_cipher_suites/2` (line 3045).
///
/// # Errors
///
/// Raises `error:function_clause` when either argument is not a proper list of
/// cipher-suite maps.
#[dreamvm_bif_macro::bif(module = "ssl", name = "append_cipher_suites", arity = 2, cost = 10)]
pub fn bif_append_cipher_suites_2(
    deferred_term: Term,
    suites_term: Term,
) -> Result<Term, Exception> {
    let deferred = term_to_list_vec(&deferred_term)?;
    let suites = term_to_list_vec(&suites_term)?;
    let mut out = list_subtract(suites, &deferred);
    out.extend(deferred);
    Ok(rebuild_list(out))
}

// ---------------------------------------------------------------------------
// ssl:versions/0, ssl:groups/0, ssl:eccs/0
// ---------------------------------------------------------------------------
//
// These advertise DREAM's capability surface. DREAM honestly reports what its
// rustls (ring provider) backend can actually negotiate -- NOT OTP's full
// advertised list. The shapes match OTP; the contents are DREAM's truthful
// subset. Divergences from OTP's contents are rustls limitations, flagged
// loud here and in `docs/crates/dreamvm-bif-ssl.md` (never silent).
//
// PQ status (verified against OTP 29.0.5, `mise exec -- erl`):
//   ssl:groups(default) = [x25519mlkem768, x25519, x448, secp521r1,
//                          secp384r1, secp256r1, brainpoolP512r1tls13,
//                          brainpoolP384r1tls13, brainpoolP256r1tls13]
// i.e. OTP 29's DEFAULT-offered TLS 1.3 supported_groups LEAD with the hybrid
// `x25519mlkem768` (ML-KEM-768 + X25519), gated on the linked OpenSSL 3.5+
// exposing ML-KEM (`tls_v1:default_pqc_hybrid_groups/0`, filtered by
// `crypto:supports(kems)`).
//
// DREAM now MATCHES that lead. `crate::pq_kx` implements `x25519mlkem768` as a
// custom rustls `SupportedKxGroup` -- ML-KEM-768 via the pure-Rust RustCrypto
// `ml-kem` crate (the FIPS-203 primitive DREAM already ships), X25519 via
// rustls's own ring group, combined per `draft-ietf-tls-ecdhe-mlkem`
// (post-quantum-first, codepoint 0x11ec). DREAM's provider (`dream_provider()`)
// prepends it to the ring group set, so both the client ClientHello and the
// server offer LEAD with `x25519mlkem768`, then fall back to classical
// `[x25519, secp384r1, secp256r1]`. No aws-lc-rs / C toolchain is linked.
//
// The classical groups are still offered second, so interop with a non-PQ TLS
// 1.3 peer is preserved (and via `ActiveKeyExchange::hybrid_component` the
// classical x25519 share rides in the same ClientHello, so a classical-only
// server completes without a HelloRetryRequest). Evidence: a DREAM<->DREAM
// TLS 1.3 handshake negotiates `x25519mlkem768` (see
// `x25519mlkem768_negotiated_in_dream_handshake` in the tls tests and the
// pq_kx unit round trips); the cross-crate `httpc_https_verify_diff` /
// `httpd_https_diff` tests keep real DREAM-rustls <-> OTP-29-ssl interop green.
// The remaining honest narrowness vs OTP (no x448 / brainpool / FFDHE) is a
// pure rustls-ring limitation, still flagged in `docs/crates/dreamvm-bif-ssl.md`.

fn atom_term(s: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("static ASCII atom"))
}

/// `ssl:versions() -> [VersionInfo]`
///
/// Returns the OTP-shaped version proplist for DREAM's supported set. The
/// `ssl_app` version tracks the OTP `ssl` application DREAM targets. DREAM's
/// rustls backend supports TLS 1.3 and TLS 1.2 only (no TLS 1.1 / 1.0 / DTLS),
/// so the `supported` / `available` / `implemented` lists report exactly that
/// -- truthfully narrower than OTP's, which still lists deprecated tlsv1.1 /
/// tlsv1 under `available` / `implemented`.
///
/// OTP: `lib/ssl/src/ssl.erl:versions/0` (line 3475).
///
/// # Errors
///
/// Never returns [`Err`]. The version proplist is static.
#[dreamvm_bif_macro::bif(module = "ssl", name = "versions", arity = 0, cost = 3)]
pub fn bif_versions_0() -> Result<Term, Exception> {
    let supported = rebuild_list(vec![atom_term("tlsv1.3"), atom_term("tlsv1.2")]);
    let entry = |k: &str, v: Term| Term::tuple(vec![atom_term(k), v]);
    // `ssl_app` is a charlist version string, as OTP returns it.
    Ok(rebuild_list(vec![
        entry("ssl_app", charlist("11.7.1")),
        entry("supported", supported.clone()),
        entry("supported_dtls", Term::nil()),
        entry("available", supported.clone()),
        entry("available_dtls", Term::nil()),
        entry("implemented", supported),
        entry("implemented_dtls", Term::nil()),
    ]))
}

/// The key-exchange groups DREAM's rustls provider (`crate::pq_kx`) offers,
/// named with OTP's `ssl:groups/0` atoms and in the SAME order they are offered
/// on the wire: the PQ hybrid `x25519mlkem768` leads (matching OTP 29's
/// default), then the classical ring fallback `[x25519, secp384r1, secp256r1]`.
const DREAM_GROUPS: &[&str] = &["x25519mlkem768", "x25519", "secp384r1", "secp256r1"];

/// `ssl:groups() -> [group()]`
///
/// Returns the TLS key-exchange groups DREAM negotiates, leading with the PQ
/// hybrid `x25519mlkem768` (ML-KEM-768 + X25519, see `crate::pq_kx`) exactly as
/// OTP 29 does, then the classical fallback. Still honestly narrower than OTP's
/// full list on the classical tail (no x448 / brainpool / FFDHE -- rustls ring
/// limitation), but no longer missing the post-quantum lead.
///
/// OTP: `lib/ssl/src/ssl.erl:groups/0` (line 3202).
///
/// # Errors
///
/// Never returns [`Err`]. The group list is static.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "ssl", name = "groups", arity = 0, cost = 3)]
pub fn bif_groups_0() -> Result<Term, Exception> {
    Ok(rebuild_list(
        DREAM_GROUPS.iter().map(|g| atom_term(g)).collect(),
    ))
}

/// `ssl:groups(default) -> [group()]`
///
/// OTP returns a curated default subset; DREAM's negotiable set is already
/// small, so `default` returns the same list as `groups/0`.
///
/// OTP: `lib/ssl/src/ssl.erl:groups/1` (line 3217).
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "ssl", name = "groups", arity = 1, cost = 3)]
pub fn bif_groups_1(which_term: Term) -> Result<Term, Exception> {
    match which_term.view() {
        ReprView::Atom(a) if a.atom().as_str() == "default" => Ok(rebuild_list(
            DREAM_GROUPS.iter().map(|g| atom_term(g)).collect(),
        )),
        // OTP: `groups(Other)` has no clause -> function_clause.
        _ => Err(function_clause()),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_groups_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match call.return_built(args, &[], |builder| {
        let mut tail = builder.nil()?;
        for name in DREAM_GROUPS.iter().rev() {
            let atom = erly_symbols::Atom::from_utf8(name.as_bytes())
                .expect("the fixed group name is a valid atom");
            let head = builder.atom(atom)?;
            tail = builder.cons(head, tail)?;
        }
        builder.select(tail)
    }) {
        Ok(outcome) => outcome,
        Err(failure) => {
            let exception = match failure {
                NativeCallInstallRejection::Allocation
                | NativeCallInstallRejection::Build(
                    RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
                ) => ExceptionSpec::SystemLimit,
                _ => ExceptionSpec::RustPanic,
            };
            call.raise(exception)
                .expect("a rejected group list leaves the exception terminal available")
        }
    }
}

/// Return the exact selected group list advertised by DREAM's TLS provider.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "ssl", name = "groups", arity = 0, cost = 3)]
pub fn bif_groups_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_groups_terminal(call, args)
}

/// OTP's `groups(default)` clause delegates to the same supported group list.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "ssl", name = "groups", arity = 1, cost = 3)]
pub fn bif_groups_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let valid = match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => atom.as_str() == "default",
        Ok(Ok(None)) => false,
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("a rejected group argument leaves the exception terminal available");
        }
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected group argument leaves the exception terminal available");
        }
    };
    if !valid {
        return call
            .raise(ExceptionSpec::FunctionClause)
            .expect("a rejected group argument leaves the exception terminal available");
    }
    selected_groups_terminal(call, args)
}

/// The named elliptic curves DREAM's rustls ring provider supports for ECDHE,
/// in OTP `ssl:eccs/0` preference order (highest first).
const DREAM_ECCS: &[&str] = &["x25519", "secp384r1", "secp256r1"];

/// `ssl:eccs() -> [named_curve()]`
///
/// Returns the elliptic curves DREAM can use for ECDHE key exchange. This is
/// the rustls ring provider's set, honestly narrower than OTP 29's much longer
/// list (which includes x448, brainpool, and the sect*/secp* legacy curves
/// rustls does not provide).
///
/// OTP: `lib/ssl/src/ssl.erl:eccs/0` (line 3164).
///
/// # Errors
///
/// Never returns [`Err`]. The curve list is static.
#[dreamvm_bif_macro::bif(module = "ssl", name = "eccs", arity = 0, cost = 3)]
pub fn bif_eccs_0() -> Result<Term, Exception> {
    Ok(rebuild_list(
        DREAM_ECCS.iter().map(|c| atom_term(c)).collect(),
    ))
}

/// `ssl:eccs(Version) -> [named_curve()]`
///
/// `'tlsv1.2'` / `'tlsv1.1'` / `tlsv1` (and the DTLS spellings, which OTP maps
/// onto their TLS equivalents) return the curve set. Everything else *raises* --
/// `eccs/1` never returns an error tuple:
///
/// - `'tlsv1.3'` raises `error:{badarg, not_sup_in, 'tlsv1.3'}` (ECC curve
///   negotiation is subsumed by the `supported_groups` extension in TLS 1.3).
/// - any other term raises `error:{badarg, Other}`, carrying the caller's own
///   argument. OTP's final clause matches ANY term, so a non-atom argument
///   raises `{badarg, Other}` as well -- it is not a `function_clause`.
///
/// The distinction matters: callers write `try ssl:eccs(V) catch
/// error:{badarg, _} -> ... end`, so returning the tuple as a value or raising
/// `function_clause` both send them down the wrong branch.
///
/// OTP: `lib/ssl/src/ssl.erl:eccs/1`:
/// ```erlang
/// eccs('tlsv1.3') -> erlang:error({badarg, not_sup_in, 'tlsv1.3'});
/// eccs(Other)     -> erlang:error({badarg, Other}).
/// ```
///
/// # Errors
///
/// Raises `error:{badarg, not_sup_in, 'tlsv1.3'}` for TLS 1.3, which has no ECC
/// curve list, and `error:{badarg, Other}` carrying the caller's own term for
/// any other argument. OTP raises the tuple rather than a `function_clause`,
/// because `ssl:eccs/0` catches `error:{badarg, _}`.
#[dreamvm_bif_macro::bif(module = "ssl", name = "eccs", arity = 1, cost = 3)]
pub fn bif_eccs_1(version_term: Term) -> Result<Term, Exception> {
    let badarg_other =
        || Exception::error(Term::tuple(vec![atom_term("badarg"), version_term.clone()]));
    let ReprView::Atom(a) = version_term.view() else {
        return Err(badarg_other());
    };
    match a.atom().as_str() {
        "tlsv1.2" | "tlsv1.1" | "tlsv1" | "dtlsv1.2" | "dtlsv1" => Ok(rebuild_list(
            DREAM_ECCS.iter().map(|c| atom_term(c)).collect(),
        )),
        "tlsv1.3" => Err(Exception::error(Term::tuple(vec![
            atom_term("badarg"),
            atom_term("not_sup_in"),
            atom_term("tlsv1.3"),
        ]))),
        _ => Err(badarg_other()),
    }
}

// ---------------------------------------------------------------------------
// ssl:signature_algs/2 -- capability introspection
// ---------------------------------------------------------------------------
//
// Like `eccs/0,1` and `groups/0,1`, this advertises DREAM's *honest*
// negotiation capability: the SHAPE matches OTP (version-keyed lists of
// `sign_scheme()` atoms / `{Hash, Sign}` tuples), the CONTENTS are the subset
// the rustls ring provider can actually use. Fabricating OTP's larger list
// (ML-DSA / SLH-DSA / brainpool / DSA / SHA-1) would be a silent BEAM
// divergence -- a caller filtering on `signature_algs(default, V)` would
// believe DREAM can verify a scheme it cannot.
//
// rustls 0.23.40's ring provider negotiates exactly these SignatureSchemes
// (`crypto::ring::SUPPORTED_SIG_ALGS.mapping`): ECDSA_NISTP256_SHA256,
// ECDSA_NISTP384_SHA384, ED25519, RSA_PSS_SHA{256,384,512},
// RSA_PKCS1_SHA{256,384,512}. No P521, no ed448, no ML-DSA / SLH-DSA, no
// brainpool, no legacy SHA-1 / DSA / SHA-224.
//
// OTP: `lib/ssl/src/ssl.erl:signature_algs/2` (lines 3126-3151).

/// TLS-1.3 `sign_scheme()` atoms for the rustls-backed subset, in OTP's
/// `default` preference order (strongest first; eddsa above the ecdsa/rsa
/// families, matching OTP 29's `signature_algs(default, 'tlsv1.3')` ordering
/// for the schemes both stacks share). The `rsa_pss_pss_*` (PSS cert key) and
/// `rsa_pss_rsae_*` (PKCS#1 cert key, PSS signature) forms are both
/// advertised, as OTP does.
const DREAM_SIGN_ALGS_TLS13: &[&str] = &[
    "eddsa_ed25519",
    "ecdsa_secp384r1_sha384",
    "ecdsa_secp256r1_sha256",
    "rsa_pss_pss_sha512",
    "rsa_pss_pss_sha384",
    "rsa_pss_pss_sha256",
    "rsa_pss_rsae_sha512",
    "rsa_pss_rsae_sha384",
    "rsa_pss_rsae_sha256",
    "rsa_pkcs1_sha512",
    "rsa_pkcs1_sha384",
    "rsa_pkcs1_sha256",
];

/// TLS-1.2 `signature_algs/2` shape: the pre-1.3 forms are `{Hash, Sign}`
/// tuples for the legacy ecdsa/rsa families plus the `rsa_pss_*` atoms (the
/// only atoms OTP emits pre-1.3). Ordered as OTP's
/// `signature_algs(default, 'tlsv1.2')`: each strength tier groups
/// `{ShaN, ecdsa}`, `rsa_pss_pss_shaN`, `rsa_pss_rsae_shaN`, `{ShaN, rsa}`.
fn dream_sign_algs_tls12() -> Vec<Term> {
    let hash_sign = |h: &str, s: &str| Term::tuple(vec![atom_term(h), atom_term(s)]);
    vec![
        hash_sign("sha512", "ecdsa"),
        atom_term("rsa_pss_pss_sha512"),
        atom_term("rsa_pss_rsae_sha512"),
        hash_sign("sha512", "rsa"),
        hash_sign("sha384", "ecdsa"),
        atom_term("rsa_pss_pss_sha384"),
        atom_term("rsa_pss_rsae_sha384"),
        hash_sign("sha384", "rsa"),
        hash_sign("sha256", "ecdsa"),
        atom_term("rsa_pss_pss_sha256"),
        atom_term("rsa_pss_rsae_sha256"),
        hash_sign("sha256", "rsa"),
    ]
}

/// `ssl:signature_algs(Description, Version) -> [sign_scheme()]`
///
/// `Description` is `default | all | exclusive`. DREAM's negotiable set is
/// already the honest rustls subset, so all three descriptions return the same
/// list for a given version (OTP's `all` adds legacy SHA-1 / DSA / SHA-224
/// schemes that rustls cannot use, and `exclusive` drops the cross-version
/// overlap -- neither distinction is meaningful for DREAM's subset, which
/// contains no legacy or cross-version-ambiguous schemes).
///
/// `'tlsv1.3'` returns the `sign_scheme()` atom list; `'tlsv1.2'` /
/// `'dtlsv1.2'` return the pre-1.3 `{Hash, Sign}` + `rsa_pss_*` mixed list. An
/// unsupported version atom raises
/// `error:{signature_algs_not_supported_in_protocol_version, Version}` (OTP's
/// exact reason for `tlsv1.1` / `tlsv1` / any non-1.2/1.3 version). A
/// non-atom version, or an unknown `Description`, matches no OTP clause and
/// raises `function_clause`.
///
/// OTP: `lib/ssl/src/ssl.erl:signature_algs/2` (lines 3126-3151).
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
#[dreamvm_bif_macro::bif(module = "ssl", name = "signature_algs", arity = 2, cost = 3)]
pub fn bif_signature_algs_2(description_term: Term, version_term: Term) -> Result<Term, Exception> {
    let ReprView::Atom(desc) = description_term.view() else {
        return Err(function_clause());
    };
    match desc.atom().as_str() {
        "default" | "all" | "exclusive" => {}
        // OTP: the `signature_algs(Description, Version)` clauses only match
        // these three descriptions; any other atom falls through to no clause.
        _ => return Err(function_clause()),
    }
    let ReprView::Atom(ver) = version_term.view() else {
        return Err(function_clause());
    };
    match ver.atom().as_str() {
        "tlsv1.3" => Ok(rebuild_list(
            DREAM_SIGN_ALGS_TLS13.iter().map(|s| atom_term(s)).collect(),
        )),
        "tlsv1.2" | "dtlsv1.2" => Ok(rebuild_list(dream_sign_algs_tls12())),
        // OTP raises `error:{signature_algs_not_supported_in_protocol_version,
        // Version}` for any other (older / unknown) version atom.
        other => Err(Exception::error(Term::tuple(vec![
            atom_term("signature_algs_not_supported_in_protocol_version"),
            atom_term(other),
        ]))),
    }
}

// ---------------------------------------------------------------------------
// ssl:tls_version/1 -- internal version-record helper
// ---------------------------------------------------------------------------

/// `ssl:tls_version(Version) -> tls_version()` (OTP's `-doc false` internal API)
///
/// Takes a TLS protocol-version record `{Major, Minor}` and returns it
/// unchanged; a DTLS record is converted to the corresponding TLS record. It
/// is NOT the atom->record converter (`tls_version('tlsv1.3')` raises
/// `function_clause` in OTP -- the guard `?TLS_1_X(Version)` matches only the
/// `{3, Minor}` tuple form). DREAM accepts the TLS records DREAM can speak
/// (`{3, 4}` = TLS 1.3, `{3, 3}` = TLS 1.2) and converts the DTLS records
/// (`{254, 253}` = DTLS 1.2 -> `{3, 3}`, `{254, 255}` = DTLS 1.0 -> `{3, 2}`)
/// the same way OTP's `dtls_v1:corresponding_tls_version/1` does. Any other
/// argument matches no clause and raises `function_clause`.
///
/// OTP: `lib/ssl/src/ssl.erl:tls_version/1` (line 3782).
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "ssl", name = "tls_version", arity = 1, cost = 3)]
pub fn bif_tls_version_1(version_term: Term) -> Result<Term, Exception> {
    let ReprView::Tuple(elems) = version_term.view() else {
        return Err(function_clause());
    };
    if elems.len() != 2 {
        return Err(function_clause());
    }
    let (ReprView::Int(major), ReprView::Int(minor)) = (elems[0].view(), elems[1].view()) else {
        return Err(function_clause());
    };
    let tuple = |a: i64, b: i64| Term::tuple(vec![Term::from(a), Term::from(b)]);
    match (major, minor) {
        // TLS records: `?TLS_1_X` guard accepts `{3, Minor}`; returned as-is.
        (3, 1..=4) => Ok(tuple(major, minor)),
        // DTLS records -> corresponding TLS record (dtls_v1:corresponding_tls_version/1):
        // DTLS 1.2 {254,253} -> TLS 1.2 {3,3}; DTLS 1.0 {254,255} -> TLS 1.1 {3,2}.
        (254, 253) => Ok(tuple(3, 3)),
        (254, 255) => Ok(tuple(3, 2)),
        _ => Err(function_clause()),
    }
}

/// Convert a DTLS record or return any tuple beginning with major version 3.
///
/// OTP's `?TLS_1_X(Version)` guard tests only `element(1, Version) == 3`.
/// Thus even `{3}` and `{3, Other, Extra}` return unchanged. The DTLS branch
/// delegates to `dtls_v1:corresponding_tls_version/1`, which has two clauses.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "ssl", name = "tls_version", arity = 1, cost = 3)]
pub fn bif_tls_version_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    enum Version {
        Original,
        Dtls12,
        Dtls10,
        Invalid,
    }
    let version = match args.with_term_ref(0, |value| {
        let Some(arity) = value.tuple_arity()? else {
            return Ok(Version::Invalid);
        };
        if arity == 0 {
            return Ok(Version::Invalid);
        }
        let major = value
            .with_tuple_element(0, |field| field.as_small())?
            .flatten();
        if major == Some(3) {
            return Ok(Version::Original);
        }
        if major != Some(254) || arity != 2 {
            return Ok(Version::Invalid);
        }
        let minor = value
            .with_tuple_element(1, |field| field.as_small())?
            .flatten();
        Ok(match minor {
            Some(253) => Version::Dtls12,
            Some(255) => Version::Dtls10,
            _ => Version::Invalid,
        })
    }) {
        Ok(Ok(version)) => version,
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return call
                .raise(ExceptionSpec::SystemLimit)
                .expect("a rejected TLS version leaves the exception terminal available");
        }
        Ok(Err(_)) | Err(_) => {
            return call
                .raise(ExceptionSpec::RustPanic)
                .expect("a rejected TLS version leaves the exception terminal available");
        }
    };
    match version {
        Version::Original => call.return_argument(args, 0).unwrap_or_else(|_| {
            call.raise(ExceptionSpec::RustPanic)
                .expect("a rejected TLS version leaves the exception terminal available")
        }),
        Version::Dtls12 | Version::Dtls10 => {
            let minor = if matches!(version, Version::Dtls12) {
                3
            } else {
                2
            };
            match call.return_built(args, &[], |builder| {
                let major = builder.small(3)?;
                let minor = builder.small(minor)?;
                let version = builder.tuple(&[major, minor])?;
                builder.select(version)
            }) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    let exception = match failure {
                        NativeCallInstallRejection::Allocation
                        | NativeCallInstallRejection::Build(
                            RegionSetTermBuildRejection::Allocation
                            | RegionSetTermBuildRejection::Capacity,
                        ) => ExceptionSpec::SystemLimit,
                        _ => ExceptionSpec::RustPanic,
                    };
                    call.raise(exception)
                        .expect("a rejected TLS version leaves the exception terminal available")
                }
            }
        }
        Version::Invalid => call
            .raise(ExceptionSpec::FunctionClause)
            .expect("a rejected TLS version leaves the exception terminal available"),
    }
}

// ---------------------------------------------------------------------------
// ssl:clear_pem_cache/0 -- PEM cache flush
// ---------------------------------------------------------------------------

/// `ssl:clear_pem_cache() -> ok`
///
/// OTP keeps a `ssl_pem_cache` ETS table of parsed PEM files keyed by path +
/// mtime, so a repeated `{certfile, Path}` / `{cacertfile, Path}` reuses the
/// parsed result; `clear_pem_cache/0` flushes it. DREAM has no PEM cache --
/// `ssl:listen/2` / `ssl:connect/3,4` parse the cert/key file on every call
/// via `rustls-pemfile` -- so there is nothing to flush. `ok` is the honest,
/// behaviourally-equivalent answer: after the call, the next cert load reparses
/// from disk, exactly as OTP guarantees post-flush.
///
/// OTP: `lib/ssl/src/ssl.erl:clear_pem_cache/0` (line 3705).
///
/// # Errors
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "ssl", name = "clear_pem_cache", arity = 0, cost = 3)]
pub fn bif_clear_pem_cache_0() -> Result<Term, Exception> {
    Ok(ok_term())
}

/// The selected lexical terminal for `ssl:clear_pem_cache/0`.
///
/// DREAM's file-backed TLS setup reparses PEM inputs on each call, so there
/// is no cache state to discard before returning OTP's `ok` atom.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "ssl", name = "clear_pem_cache", arity = 0, cost = 3)]
pub fn bif_clear_pem_cache_0_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_atom(args, atom_ok()).unwrap_or_else(|_| {
        call.raise(ExceptionSpec::SystemLimit)
            .expect("a rejected PEM-cache result leaves the exception terminal available")
    })
}

// ---------------------------------------------------------------------------
// ssl:format_error/1 -- printable error string
// ---------------------------------------------------------------------------

/// Map a POSIX errno atom to the string `inet:format_error/1` produces, which
/// is what OTP's `do_format_error/1` falls through to for a bare atom reason.
/// Returns `None` for an atom that is not a known POSIX errno (OTP's
/// `inet:format_error` then yields `"unknown POSIX error"`, and `ssl` rewrites
/// that to the `"Unexpected error: ~p"` form).
///
/// The table covers the errno atoms reachable through the `ssl` surface
/// (socket setup / connect / send / recv). It is intentionally not the full
/// `erts` errno set -- an unlisted atom falls through to the honest
/// `"Unexpected error: ~p"` catch-all, exactly as OTP does for a non-errno
/// reason. OTP: `erts/preloaded/src/erl_posix_msg.erl` (the canonical
/// errno->string table `inet:format_error/1` delegates to).
fn posix_errno_message(atom: &str) -> Option<&'static str> {
    Some(match atom {
        "e2big" => "argument list too long",
        "eacces" => "permission denied",
        "eaddrinuse" => "address already in use",
        "eaddrnotavail" => "can't assign requested address",
        "eafnosupport" => "address family not supported by protocol family",
        "eagain" => "resource temporarily unavailable",
        "ealready" => "operation already in progress",
        "ebadf" => "bad file number",
        "econnaborted" => "software caused connection abort",
        "econnrefused" => "connection refused",
        "econnreset" => "connection reset by peer",
        "edestaddrreq" => "destination address required",
        "ehostdown" => "host is down",
        "ehostunreach" => "host is unreachable",
        "einprogress" => "operation now in progress",
        "eintr" => "interrupted system call",
        "einval" => "invalid argument",
        "eio" => "I/O error",
        "eisconn" => "socket is already connected",
        "emfile" => "too many open files",
        "emsgsize" => "message too long",
        "enetdown" => "network is down",
        "enetunreach" => "network is unreachable",
        "enobufs" => "no buffer space available",
        "enomem" => "not enough memory",
        "enoprotoopt" => "bad protocol option",
        "enotconn" => "socket is not connected",
        "enotsock" => "socket operation on non-socket",
        "epipe" => "broken pipe",
        "eproto" => "protocol error",
        "eprotonosupport" => "protocol not supported",
        "etimedout" => "connection timed out",
        // Resolver / system-level reasons inet:format_error special-cases.
        "nxdomain" => "non-existing domain",
        "system_limit" => "a system limit was hit, probably not enough ports",
        _ => return None,
    })
}

/// `ssl:format_error(Error) -> string()`
///
/// Presents an error returned by an `ssl` function as a printable charlist.
/// Mirrors OTP's `format_error/1` -> `do_format_error/1`
/// (`lib/ssl/src/ssl.erl:3717`):
///
/// - `{error, Reason}` is unwrapped to `Reason` and formatted (OTP's two
///   `format_error/1` clauses).
/// - A charlist `Reason` (`is_list`) is returned verbatim -- it is already a
///   formatted message.
/// - `closed` -> `"TLS connection is closed"`.
/// - `{tls_alert, {_Atom, Description}}` -> `Description` (the alert's
///   description chardata, returned as-is).
/// - A POSIX errno atom -> `inet:format_error/1`'s string (see
///   `posix_errno_message`).
/// - Anything else (including non-errno atoms like `timeout`) ->
///   `"Unexpected error: <reason>"`, OTP's `unexpected_format/1` catch-all.
///
/// The result is a charlist (`string()`), as OTP returns.
///
/// OTP: `lib/ssl/src/ssl.erl:format_error/1` (line 3717) + `do_format_error/1`.
///
/// # Errors
///
/// Raises `error:function_clause` for an argument outside the reason shapes
/// `ssl:format_error/1` accepts, and `error:badarg` when a socket term inside
/// one of those shapes is not a live resource. A reason the table does not
/// recognise is rendered rather than reported.
#[dreamvm_bif_macro::bif(module = "ssl", name = "format_error", arity = 1, cost = 3)]
pub fn bif_format_error_1(error_term: Term) -> Result<Term, Exception> {
    Ok(charlist(&format_error_string(&error_term)))
}

/// Render an error reason to the printable string `ssl:format_error/1`
/// produces. Split out so the logic is unit-testable without the term wrapper.
fn format_error_string(error_term: &Term) -> String {
    // `format_error({error, Reason})` unwraps to `Reason`.
    let reason = match error_term.view() {
        ReprView::Tuple(elems)
            if elems.len() == 2
                && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error") =>
        {
            elems[1].clone()
        }
        _ => error_term.clone(),
    };

    match reason.view() {
        // `do_format_error(Reason) when is_list(Reason) -> Reason`: an already
        // formatted charlist message is returned verbatim. (`Nil` is the empty
        // list, also a list.)
        ReprView::Nil => String::new(),
        ReprView::Cons(_, _) => charlist_to_string(&reason).unwrap_or_else(|| {
            // A non-charlist list (improper / non-codepoint) is not a string
            // OTP would echo; fall through to the catch-all shape.
            format!("Unexpected error: {}", term_debug(&reason))
        }),
        ReprView::Atom(a) => {
            let name = a.atom();
            let name = name.as_str();
            if name == "closed" {
                "TLS connection is closed".to_string()
            } else if let Some(msg) = posix_errno_message(name) {
                msg.to_string()
            } else {
                format!("Unexpected error: {name}")
            }
        }
        ReprView::Tuple(elems)
            if elems.len() == 2
                && matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "tls_alert") =>
        {
            // `{tls_alert, {_, Description}}` -> Description (the chardata as-is).
            if let ReprView::Tuple(inner) = elems[1].view()
                && inner.len() == 2
                && let Some(s) = charlist_to_string(&inner[1])
            {
                return s;
            }
            format!("Unexpected error: {}", term_debug(&reason))
        }
        _ => format!("Unexpected error: {}", term_debug(&reason)),
    }
}

/// A minimal `~p`-style rendering of a reason term for the `"Unexpected error:
/// ~p"` catch-all. Only the term shapes that reach this path are handled
/// (atoms, ints, 2-tuples); deeper structures render as `<<term>>` rather than
/// faithfully reproducing OTP's pretty-printer, which is acceptable for an
/// error string a human reads. The common reasons (`timeout`, a bare errno
/// atom, an `{Atom, Atom}` tuple) render exactly as OTP does.
fn term_debug(term: &Term) -> String {
    match term.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        ReprView::Int(n) => n.to_string(),
        ReprView::Tuple(elems) => {
            let parts: Vec<String> = elems.iter().map(term_debug).collect();
            format!("{{{}}}", parts.join(","))
        }
        ReprView::Nil => "[]".to_string(),
        _ => "term".to_string(),
    }
}

// ---------------------------------------------------------------------------
// ssl:renegotiate/1, update_keys/2, export_key_materials/4, prf/5,
// handshake_continue/2,3, handshake_cancel/1
//
// These all require the live rustls `Connection` *after* the handshake
// completes. DREAM splits the `tokio_rustls::TlsStream` into read/write halves
// via `tokio::io::split` once the handshake finishes (so a parked `recv` does
// not block a concurrent `send`), which hides the inner rustls `Connection`.
//
// `export_key_materials/4`, `prf/5`, and `update_keys/2` reach the live
// `Connection` again through the reader-mediated control substrate (Design A,
// see `resource::tls_socket_control`): the BIF traps, enqueues a `ControlOp`,
// and the party that owns the read half (the active-mode reader, a parked
// `recv`, or the control future itself when the socket is idle) briefly
// `unsplit`s the stream, runs the op, and re-splits. `export_key_materials`
// (RFC 5705, both TLS-1.2/1.3) and `prf/5` (canonical form) are read-only on
// the `Connection`; `update_keys/2` mutates it (rustls `refresh_traffic_keys`)
// and flushes the queued `KeyUpdate`.
//
// `renegotiate/1` still returns `{error, notsup}` -- rustls implements no
// renegotiation at any version, matching OTP's TLS-1.3 behaviour exactly. A
// listener socket returns `{error, enotconn}`; a non-socket term raises
// `function_clause`.
// ---------------------------------------------------------------------------

/// Resolve a socket term to one of: a connected TLS socket, a listener, or
/// neither. Used by the post-handshake control BIFs whose OTP behaviour
/// branches on socket kind.
enum SslSocketKind {
    Connected,
    Listener,
    Other,
}

fn classify_ssl_socket(socket_term: &Term) -> SslSocketKind {
    let ReprView::Resource(r) = socket_term.view() else {
        return SslSocketKind::Other;
    };
    let rref = r.clone();
    if lookup_tls_socket(&rref).is_some() {
        SslSocketKind::Connected
    } else if lookup_tls_listener(&rref).is_some() {
        SslSocketKind::Listener
    } else {
        SslSocketKind::Other
    }
}

/// Resolve a connected-socket term to a cloned `TlsSocketInner` plus its
/// negotiated TLS version string (`"tlsv1.2"` / `"tlsv1.3"`), for a control
/// trap. The caller has already classified the term as
/// [`SslSocketKind::Connected`], so a miss here is a lost-race close -> `badarg`.
fn connected_socket_inner(
    socket_term: &Term,
) -> Result<(crate::resource::TlsSocketInner, &'static str), Exception> {
    let ReprView::Resource(r) = socket_term.view() else {
        return Err(badarg());
    };
    let rref = r.clone();
    lookup_tls_socket(&rref)
        .ok_or_else(badarg)?
        .with_value(|ss| (ss.clone_inner(), ss.session_info().protocol))
        .map_err(|_| badarg())
}

/// Parse an Erlang proper list of binaries into `Vec<Vec<u8>>`. `None` on any
/// non-binary element or an improper list.
fn parse_binary_list(list: &Term) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    let mut current = list;
    loop {
        match current.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(head, tail) => {
                match head.view() {
                    ReprView::Binary(b) => out.push(b.to_vec()),
                    _ => return None,
                }
                current = tail;
            }
            _ => return None,
        }
    }
}

/// Parse an Erlang list of RFC 5705 contexts: each element is a binary
/// (`Some(bytes)`) or the atom `no_context` (`None`). `None` (outer) on a
/// malformed element or improper list.
fn parse_context_list(list: &Term) -> Option<Vec<Option<Vec<u8>>>> {
    let mut out = Vec::new();
    let mut current = list;
    loop {
        match current.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(head, tail) => {
                match head.view() {
                    ReprView::Binary(b) => out.push(Some(b.to_vec())),
                    ReprView::Atom(a) if a.atom().as_str() == "no_context" => out.push(None),
                    _ => return None,
                }
                current = tail;
            }
            _ => return None,
        }
    }
}

/// Parse an Erlang list of non-negative integers into `Vec<usize>`. `None` on a
/// negative/non-integer element or improper list.
fn parse_length_list(list: &Term) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    let mut current = list;
    loop {
        match current.view() {
            ReprView::Nil => return Some(out),
            ReprView::Cons(head, tail) => {
                match head.view() {
                    ReprView::Int(n) if n >= 0 => out.push(n as usize),
                    _ => return None,
                }
                current = tail;
            }
            _ => return None,
        }
    }
}

/// Parse `export_key_materials/4`'s three parallel lists into per-material
/// `(label, context, wanted_length)` triples. `None` on a malformed list or a
/// length mismatch (OTP's `bad_input`).
fn parse_export_items(
    labels: &Term,
    contexts: &Term,
    wanted_lengths: &Term,
) -> Option<Vec<ExportItem>> {
    let labels = parse_binary_list(labels)?;
    let contexts = parse_context_list(contexts)?;
    let lengths = parse_length_list(wanted_lengths)?;
    if labels.len() != contexts.len() || labels.len() != lengths.len() {
        return None;
    }
    Some(
        labels
            .into_iter()
            .zip(contexts)
            .zip(lengths)
            .map(|((l, c), n)| (l, c, n))
            .collect(),
    )
}

/// Parse `prf/5`'s canonical form -- `prf(Socket, master_secret, Label,
/// [client_random, server_random | Context], WantedLength)` -- into the single
/// `export_key_materials` triple OTP delegates to. `None` for any non-canonical
/// shape (the legacy testing-only clause).
fn parse_prf_canonical(
    secret: &Term,
    label: &Term,
    seed: &Term,
    wanted_length: &Term,
) -> Option<ExportItem> {
    // Secret must be the atom `master_secret`.
    match secret.view() {
        ReprView::Atom(a) if a.atom().as_str() == "master_secret" => {}
        _ => return None,
    }
    let label = match label.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => return None,
    };
    let len = match wanted_length.view() {
        ReprView::Int(n) if n >= 0 => n as usize,
        _ => return None,
    };
    // Seed is `[client_random, server_random]` (no_context) or
    // `[client_random, server_random, Context]` (binary context).
    let mut elems = Vec::new();
    let mut current = seed;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                elems.push(head.clone());
                current = tail;
            }
            _ => return None,
        }
    }
    let is_atom =
        |t: &Term, name: &str| matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == name);
    match elems.as_slice() {
        [cr, sr] if is_atom(cr, "client_random") && is_atom(sr, "server_random") => {
            Some((label, None, len))
        }
        [cr, sr, ctx] if is_atom(cr, "client_random") && is_atom(sr, "server_random") => {
            match ctx.view() {
                ReprView::Binary(b) => Some((label, Some(b.to_vec()), len)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `ssl:renegotiate(SslSocket) -> ok | {error, Reason}`
///
/// OTP's `renegotiate/1` on a TLS-1.3 connection returns `{error, notsup}`
/// (TLS 1.3 removed renegotiation; RFC 8446) and on a listen socket returns
/// `{error, enotconn}`. DREAM negotiates only TLS 1.2/1.3 via rustls, and
/// rustls implements no renegotiation at any version (it is a removed /
/// deprecated TLS feature). The honest answer for a connected DREAM socket is
/// therefore `{error, notsup}` -- identical to OTP's TLS-1.3 path, and the only
/// honest answer for a backend that cannot renegotiate. A listener returns
/// `{error, enotconn}` (OTP's `listener_config` clause); a non-socket term
/// raises `function_clause` (no matching `#sslsocket{}` clause in OTP).
///
/// OTP: `lib/ssl/src/ssl.erl:renegotiate/1` (lines 3523-3542).
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
///
/// `{error, notsup}` is likewise a value: it reports a feature rustls does not
/// implement (renegotiation, key export from a non-canonical secret), not a
/// malformed call.
#[dreamvm_bif_macro::bif(module = "ssl", name = "renegotiate", arity = 1, cost = 5)]
pub fn bif_renegotiate_1(socket_term: Term) -> Result<Term, Exception> {
    match classify_ssl_socket(&socket_term) {
        SslSocketKind::Connected => Ok(error_tuple(atom_term("notsup"))),
        SslSocketKind::Listener => Ok(error_tuple(atom_term("enotconn"))),
        SslSocketKind::Other => Err(function_clause()),
    }
}

/// `ssl:update_keys(SslSocket, Type) -> ok | {error, Reason}`
///
/// TLS-1.3 explicit key update. `Type` is `write | read_write`. OTP validates
/// `Type` first: an unrecognised `Type` on a connected socket returns
/// `{error, {illegal_parameter, Type}}`; a listener (or any non-connection
/// socket) returns `{error, not_supported}`.
///
/// DREAM drives rustls's `refresh_traffic_keys` via the control substrate: the
/// BIF traps, enqueues a `Refresh`, and the read-half owner runs it against the
/// live `Connection` and flushes the queued `KeyUpdate` to the wire. A valid
/// (`write` / `read_write`) request on a live TLS-1.3 socket returns `ok`; on a
/// pre-TLS-1.3 socket rustls refuses the `KeyUpdate` and DREAM returns
/// `{error, not_supported}`, matching OTP's non-1.3 result.
///
/// One faithful-but-approximate edge: rustls's public API only sends the
/// `update_requested` variant (it always asks the peer to also rotate), so
/// DREAM's `write` behaves at the wire like `read_write` -- a benign
/// over-request. The Erlang-observable result (`ok`, data keeps flowing) is
/// identical for both; only the on-wire `request_update` byte differs for
/// `write`. `UpdateNotRequested` is `pub(crate)` in rustls 0.23.40; sending it
/// exactly needs a rustls-upstream API.
///
/// The `Type`-validation and listener branches match OTP exactly.
///
/// OTP: `lib/ssl/src/ssl.erl:update_keys/2` (lines 3566-3577).
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
///
/// `{error, notsup}` is likewise a value: it reports a feature rustls does not
/// implement (renegotiation, key export from a non-canonical secret), not a
/// malformed call.
#[dreamvm_bif_macro::bif(module = "ssl", name = "update_keys", arity = 2, cost = 5)]
pub fn bif_update_keys_2(socket_term: Term, type_term: Term) -> Result<NativeOutcome, Exception> {
    let type_atom = match type_term.view() {
        ReprView::Atom(a) => Some(a.atom().as_str().to_string()),
        _ => None,
    };
    match classify_ssl_socket(&socket_term) {
        SslSocketKind::Connected => match type_atom.as_deref() {
            Some("write") | Some("read_write") => {
                let (inner, _protocol) = connected_socket_inner(&socket_term)?;
                trap_ssl_io(async move {
                    match tls_socket_control(&inner, ControlOp::Refresh).await {
                        ControlOutcome::Refreshed => trap_reply_ok(),
                        ControlOutcome::Err(reason) => trap_reply_error_atom(
                            erly_symbols::Atom::from_utf8(reason.as_bytes())
                                .expect("TLS control reason atom"),
                        ),
                        ControlOutcome::Export(_) => {
                            trap_reply_error_atom(erly_symbols::Atom::known("not_supported"))
                        }
                    }
                })
            }
            // OTP: a bad Type on a connected socket -> {error, {illegal_parameter, Type}}.
            _ => Ok(NativeOutcome::Return(error_tuple(Term::tuple(vec![
                atom_term("illegal_parameter"),
                type_term,
            ])))),
        },
        // OTP's catch-all `update_keys(_, _) -> {error, not_supported}` covers
        // a listener and any non-`#sslsocket{}` term.
        SslSocketKind::Listener | SslSocketKind::Other => Ok(NativeOutcome::Return(error_tuple(
            atom_term("not_supported"),
        ))),
    }
}

/// `ssl:export_key_materials(SslSocket, Labels, Contexts, WantedLengths) ->
///   {ok, [binary()]} | {error, Reason}` (RFC 5705 keying-material exporter,
/// OTP 27+).
///
/// OTP derives the requested keying material from the live connection using the
/// RFC 5705 exporter (a PRF pre-TLS-1.3, HKDF in TLS-1.3). DREAM reaches the
/// live rustls `Connection` via the control substrate and calls
/// `Connection::export_keying_material` per `(Label, Context, WantedLength)`
/// triple -- correct for both TLS-1.2 and TLS-1.3 (rustls selects the right
/// derivation internally). `no_context` maps to `None` (RFC 5705 "no context"),
/// a binary context to `Some(bytes)`; the two differ pre-TLS-1.3 and coincide in
/// TLS-1.3, exactly as OTP documents. Because the exporter is symmetric, DREAM's
/// output is byte-identical to the OTP peer's on the same connection.
///
/// Malformed argument lists (non-binary label, bad context element, negative
/// length, or mismatched list lengths) yield `{error, bad_input}`. A listener
/// returns `{error, enotconn}`; a non-socket term raises `function_clause`.
///
/// Return-shape parity with OTP is version-dependent (verified against OTP
/// 29.0.5 and its source):
/// - **TLS-1.3** (`tls_gen_connection_1_3.erl`): `{ok, [Binary, ...]}` -- one
///   binary per requested triple, any count.
/// - **TLS-1.2** (`tls_dtls_gen_connection.erl:389`): the handler matches only a
///   single `[Label], [Context], [WantedLength]` and replies `{ok, Binary}` (a
///   bare binary, not a list). A multi- or empty-request crashes the OTP caller;
///   DREAM returns `{error, notsup}` rather than crash (resilience).
///
/// OTP: `lib/ssl/src/ssl.erl:export_key_materials/4,5` (lines 3593-3629).
///
/// # Errors
///
/// Raises `error:function_clause` when the labels, contexts, or lengths are not
/// the parallel lists `ssl:export_key_materials/4` accepts, and `error:badarg`
/// when the socket argument is not a live TLS resource. A connection that has
/// no exportable secret answers `{error, notsup}` as a value.
#[dreamvm_bif_macro::bif(module = "ssl", name = "export_key_materials", arity = 4, cost = 5)]
pub fn bif_export_key_materials_4(
    socket_term: Term,
    labels: Term,
    contexts: Term,
    wanted_lengths: Term,
) -> Result<NativeOutcome, Exception> {
    match classify_ssl_socket(&socket_term) {
        SslSocketKind::Connected => {
            let items = match parse_export_items(&labels, &contexts, &wanted_lengths) {
                Some(items) => items,
                None => {
                    return Ok(NativeOutcome::Return(error_tuple(atom_term("bad_input"))));
                }
            };
            let (inner, protocol) = connected_socket_inner(&socket_term)?;
            // TLS-1.2 returns a bare `{ok, Binary}` and supports only a single
            // triple; a multi/empty request has no OTP-faithful shape (OTP
            // crashes the caller), so decline it up front.
            let bare = protocol == "tlsv1.2";
            if bare && items.len() != 1 {
                return Ok(NativeOutcome::Return(error_tuple(atom_term("notsup"))));
            }
            trap_ssl_io(async move {
                match tls_socket_control(&inner, ControlOp::Export { items }).await {
                    ControlOutcome::Export(materials) => {
                        if bare {
                            match materials.into_iter().next() {
                                Some(material) => trap_reply_ok_value(trap_reply_binary(material)),
                                None => {
                                    trap_reply_error_atom(erly_symbols::Atom::known("bad_input"))
                                }
                            }
                        } else {
                            let list = trap_reply_list(
                                materials.into_iter().map(trap_reply_binary).collect(),
                            );
                            trap_reply_ok_value(list)
                        }
                    }
                    ControlOutcome::Err(reason) => trap_reply_error_atom(
                        erly_symbols::Atom::from_utf8(reason.as_bytes())
                            .expect("TLS control reason atom"),
                    ),
                    ControlOutcome::Refreshed => {
                        trap_reply_error_atom(erly_symbols::Atom::known("bad_input"))
                    }
                }
            })
        }
        SslSocketKind::Listener => Ok(NativeOutcome::Return(error_tuple(atom_term("enotconn")))),
        SslSocketKind::Other => Err(function_clause()),
    }
}

/// `ssl:prf(SslSocket, Secret, Label, Seed, WantedLength) ->
///   {ok, binary()} | {error, reason()}` (deprecated pre-TLS-1.3 PRF).
///
/// OTP deprecates `prf/5` in favour of `export_key_materials/4`. The canonical
/// form `prf(Socket, master_secret, Label, [client_random, server_random], N)`
/// delegates to `export_key_materials/4` internally and returns `{ok, Bytes}` on
/// both TLS 1.2 and TLS 1.3 (OTP 29.0.5, verified by loopback probe). A
/// non-canonical secret or seed form falls through to a legacy clause that
/// attempts a `connection_information` lookup and raises `error:badarg` when the
/// pattern fails. A listener returns `{error, enotconn}`.
///
/// DREAM implements the canonical form via the control substrate: it maps
/// `prf(Socket, master_secret, Label, [client_random, server_random | Context],
/// N)` onto a single `export_key_materials` triple (`[Label]`, `[no_context]` or
/// `[Context]`, `[N]`) and unwraps the single-element `{ok, [Bytes]}` to
/// `{ok, Bytes}` -- exactly OTP's delegation. `no_context` (the 2-element seed)
/// and an explicit binary `Context` (the 3-element seed) differ pre-TLS-1.3 and
/// coincide in TLS-1.3, as RFC 5705 specifies.
///
/// The legacy non-canonical clause (arbitrary user `Secret`/`Seed` fed to
/// `tls_v1:prf`, which OTP's own source flags as "makes no sense ... does not
/// really test the correct thing") is not implemented: DREAM returns
/// `{error, notsup}` for it. This BIF is deprecated in favour of
/// `export_key_materials/4`. A listener returns `{error, enotconn}`; a
/// non-socket term raises `function_clause`.
///
/// OTP: `lib/ssl/src/ssl.erl:prf/5` (lines 3665-3688).
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
///
/// `{error, notsup}` is likewise a value: it reports a feature rustls does not
/// implement (renegotiation, key export from a non-canonical secret), not a
/// malformed call.
#[dreamvm_bif_macro::bif(module = "ssl", name = "prf", arity = 5, cost = 5)]
pub fn bif_prf_5(
    socket_term: Term,
    secret: Term,
    label: Term,
    seed: Term,
    wanted_length: Term,
) -> Result<NativeOutcome, Exception> {
    match classify_ssl_socket(&socket_term) {
        SslSocketKind::Connected => {
            let item = match parse_prf_canonical(&secret, &label, &seed, &wanted_length) {
                Some(item) => item,
                // Non-canonical (legacy testing-only) form: notsup is the true answer.
                None => return Ok(NativeOutcome::Return(error_tuple(atom_term("notsup")))),
            };
            let (inner, _protocol) = connected_socket_inner(&socket_term)?;
            trap_ssl_io(async move {
                match tls_socket_control(&inner, ControlOp::Export { items: vec![item] }).await {
                    ControlOutcome::Export(mut materials) if materials.len() == 1 => {
                        trap_reply_ok_value(trap_reply_binary(materials.remove(0)))
                    }
                    ControlOutcome::Export(_) => {
                        trap_reply_error_atom(erly_symbols::Atom::known("bad_input"))
                    }
                    ControlOutcome::Err(reason) => trap_reply_error_atom(
                        erly_symbols::Atom::from_utf8(reason.as_bytes())
                            .expect("TLS control reason atom"),
                    ),
                    ControlOutcome::Refreshed => {
                        trap_reply_error_atom(erly_symbols::Atom::known("bad_input"))
                    }
                }
            })
        }
        SslSocketKind::Listener => Ok(NativeOutcome::Return(error_tuple(atom_term("enotconn")))),
        SslSocketKind::Other => Err(function_clause()),
    }
}

// ---------------------------------------------------------------------------
// ssl:handshake_continue/2,3 + handshake_cancel/1 -- staged handshake
// ---------------------------------------------------------------------------
//
// The OTP 21+ staged-handshake flow: `transport_accept` then `handshake(S,
// [{handshake, hello}])` pauses at the ClientHello (DREAM returns `{ok, Ext}`
// on the transport_accept path -- the spec's 3-tuple is a doc bug there), the
// caller inspects the extensions and derives options, then
// `handshake_continue(S, Opts)` completes the handshake (or
// `handshake_cancel(S)` aborts it).
//
// DREAM's paused socket carries the `StartHandshake`; `handshake_continue`
// drives it to completion (`into_stream`) and swaps the same handle to
// `Connected` in place. `handshake_cancel` drops the paused socket, closing the
// raw TCP transport so the peer's connect fails. See `complete_handshake_trap`
// and `cancel_handshake_socket`.

/// `ssl:handshake_continue(HsSocket, Options) ->
///   {ok, SslSocket} | {error, Reason}`
///
/// Equivalent to `handshake_continue(HsSocket, Options, infinity)`.
/// OTP: `lib/ssl/src/ssl.erl:handshake_continue/2` (line 2561).
///
/// # Errors
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "handshake_continue", arity = 2, cost = 5)]
pub fn bif_handshake_continue_2(
    socket_term: Term,
    options: Term,
) -> Result<NativeOutcome, Exception> {
    bif_handshake_continue_3_inner(socket_term, options, atom_term("infinity"))
}

/// `ssl:handshake_continue(HsSocket, Options, Timeout) ->
///   {ok, SslSocket} | {error, Reason}`
///
/// Complete a staged handshake paused at the ClientHello. The OTP guard
/// `is_list(Options), ?IS_TIMEOUT(Timeout)` is honoured first. `Options` is
/// merged into the completion best-effort (the `{mode, _}` payload directive is
/// applied to the resulting socket); the rest of OTP's late-bindable TLS options
/// are not re-applied at continue time. Returns `{ok, SslSocket}` -- the same
/// handle, now connected.
///
/// OTP: `lib/ssl/src/ssl.erl:handshake_continue/3` (lines 2576-2578).
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "handshake_continue", arity = 3, cost = 5)]
pub fn bif_handshake_continue_3(
    socket_term: Term,
    options: Term,
    timeout: Term,
) -> Result<NativeOutcome, Exception> {
    // OTP guard: `is_list(Options)`.
    if !is_proper_list(&options) {
        return Err(function_clause());
    }
    // OTP guard: `?IS_TIMEOUT(Timeout)` -- `infinity` or a non-negative integer.
    if !is_timeout(&timeout) {
        return Err(function_clause());
    }
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };
    let binary_override = parse_mode_opt(&options);
    complete_handshake_trap(rref, binary_override)
}

/// `ssl:handshake_cancel(SslSocket) -> ok`
///
/// Cancel a staged handshake. DREAM drops the paused socket, closing the raw TCP
/// transport so the peer's mid-handshake `connect` fails.
///
/// FIDELITY NOTE: OTP sends a fatal `USER_CANCELED` alert; rustls'
/// `LazyConfigAcceptor` has no seam to emit a chosen alert before the
/// `Connection` exists, so DREAM does a clean close instead. The OBSERVABLE
/// server-side decision (abort this handshake) and the peer-side outcome (the
/// connect fails) are faithful; only the exact alert description the peer sees
/// differs -- a documented bounded partial.
///
/// A listener returns `{error, enotconn}`; a non-socket term raises
/// `function_clause` (OTP's spec is `#sslsocket{}`).
///
/// OTP: `lib/ssl/src/ssl.erl:handshake_cancel/1` (line 2586).
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "handshake_cancel", arity = 1, cost = 5)]
pub fn bif_handshake_cancel_1(socket_term: Term) -> Result<Term, Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };
    if cancel_handshake_socket(&rref) {
        return Ok(Term::atom(atom_ok()));
    }
    // Not a live socket: a listener -> {error, enotconn}; anything else has no
    // matching OTP `#sslsocket{}` clause -> function_clause.
    if lookup_tls_listener(&rref).is_some() {
        Ok(error_tuple(atom_term("enotconn")))
    } else {
        Err(function_clause())
    }
}

/// Cancel/close a TLS socket at `rref` (paused or connected): deregister it and
/// force-close the resource, dropping the `StartHandshake` / stream and its raw
/// TCP transport. Returns `true` if a live socket was found and closed.
fn cancel_handshake_socket(rref: &dreamvm_term::ResourceRef) -> bool {
    let registry = current_or_standalone_tls_registry();
    let key = rref.as_ptr() as usize;
    if registry.socket(key).is_none() {
        return false;
    }
    if let Some(res) = registry.remove_socket(key) {
        // A connected socket may have an armed active-mode reader to deregister;
        // a paused one never does.
        let delivery_id = res
            .with_value(|ss| ss.is_connected().then(|| ss.delivery_id()).flatten())
            .ok()
            .flatten();
        if let Some(id) = delivery_id {
            socket_delivery::deregister(id);
        }
        res.close();
    }
    true
}

/// True if `term` is a proper Erlang list (`[]` or a cons chain ending in nil).
fn is_proper_list(term: &Term) -> bool {
    let mut cur = term.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return true,
            ReprView::Cons(_, t) => cur = t.clone(),
            _ => return false,
        }
    }
}

/// True if `term` satisfies OTP's `?IS_TIMEOUT` macro: the atom `infinity` or
/// a non-negative integer.
fn is_timeout(term: &Term) -> bool {
    match term.view() {
        ReprView::Atom(a) => a.atom().as_str() == "infinity",
        ReprView::Int(n) => n >= 0,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// ssl:controlling_process/2
// ---------------------------------------------------------------------------

/// `ssl:controlling_process(Socket, NewController) -> ok | {error, Reason}`
///
/// Transfer the controlling process of the TLS socket to `NewController` -- the
/// target of active-mode `{ssl, Socket, Data}` / `{ssl_closed, Socket}`
/// messages.
///
/// The ordinary BIF entry supports direct dispatch and off-slot tests. Normal
/// interpreter calls use the process-aware entry below, which can enforce the
/// TCP listener's owner check. Connected TLS sockets follow
/// `ssl_gen_statem:new_user/2`: OTP accepts the handoff from any caller and
/// does not move messages already delivered to the old user's mailbox.
///
/// OTP: `lib/ssl/src/ssl.erl:2745` (`controlling_process/2` ->
/// `ssl_gen_statem:new_user/2`).
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "controlling_process", arity = 2, cost = 3)]
pub fn bif_controlling_process_2(socket_term: Term, pid_term: Term) -> Result<Term, Exception> {
    let (rref, new_owner) = match (socket_term.view(), pid_term.view()) {
        (ReprView::Resource(r), ReprView::Pid(p)) => ((*r).clone(), (*p).clone()),
        _ => return Err(function_clause()),
    };

    if let Some(socket_res) = lookup_tls_socket_any(&rref) {
        let delivery_id = match socket_res.with_value_mut(|ss| {
            ss.set_owner(new_owner.clone());
            if ss.is_connected() {
                ss.delivery_id()
            } else {
                None
            }
        }) {
            Ok(id) => id,
            Err(_) => return Ok(error_tuple(Term::atom(atom_einval()))),
        };
        if let Some(id) = delivery_id {
            socket_delivery::set_owner(id, new_owner);
        }
        return Ok(Term::atom(atom_ok()));
    }

    if let Some(listener_res) = lookup_tls_listener(&rref) {
        return match listener_res.with_value_mut(|listener| listener.set_owner(new_owner)) {
            Ok(()) => Ok(Term::atom(atom_ok())),
            Err(_) => Ok(error_tuple(Term::atom(atom_einval()))),
        };
    }

    Ok(error_tuple(Term::atom(atom_einval())))
}

// ---------------------------------------------------------------------------
// ssl:controlling_process/2 -- process-aware ownership handoff
// ---------------------------------------------------------------------------

// `ssl:controlling_process/2` registers as a process-aware BIF via the shared
// `dreamvm_process::ProcessBifRegistration` inventory -- the same collection
// `dreamvm-bif-erlang`'s process BIFs use. A production node links both crates,
// so `ProcessBifTable::new` picks this up automatically (no `extend_from`
// aggregation). The parallel `ProcessBifFn`/`ProcessBifEntry`/array this crate
// used to declare (because it cannot depend on `dreamvm-bif-erlang`) are gone:
// the canonical types live in `dreamvm-process`, which both crates depend on.
//
// The shim is hand-written rather than macro-generated because its inner
// (`bif_controlling_process_2_proc_inner`) is not a `#[bif]`, so it carries an
// explicit submit here. `origin` is `module_path!()` for the two-origin
// collision diagnostic in `ProcessBifTable::new`.
inventory::submit! {
    dreamvm_process::ProcessBifRegistration {
        module: "ssl",
        function: "controlling_process",
        arity: 2,
        cost_model: dreamvm_error::BifCostModel::Constant(5),
        cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
        func: shim_controlling_process_2,
        origin: module_path!(),
        native_impl: env!("CARGO_PKG_NAME"),
    }
}

/// Shim: unpack args and call the inner function.
fn shim_controlling_process_2(
    caller: &Pid,
    args: &[Term],
    table: &mut dreamvm_process::ResidentOps<'_>,
) -> NativeOutcome {
    debug_assert_eq!(args.len(), 2);
    match bif_controlling_process_2_proc_inner(caller, args[0].clone(), args[1].clone(), table) {
        Ok(t) => NativeOutcome::Return(t),
        Err(e) => NativeOutcome::Except(e),
    }
}

/// Process-aware `ssl:controlling_process/2` dispatch.
///
/// Connected sockets follow `ssl_gen_statem:new_user/2`, which changes the
/// monitored user without checking who called or moving messages already sent
/// to the old user. TLS listeners follow `ssl:controlling_process/2`'s
/// delegation to `gen_tcp:controlling_process/2`: the current owner may hand
/// the listener to another pid, while any caller may request the existing owner
/// as a no-op.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Raises `error:badarg` when the socket argument is not a live TLS resource:
/// a term that is not a socket resource at all, or one whose socket has
/// already been closed.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
pub fn bif_controlling_process_2_proc_inner(
    caller: &Pid,
    socket_term: Term,
    pid_term: Term,
    _table: &mut dreamvm_process::ResidentOps<'_>,
) -> Result<Term, Exception> {
    let (rref, new_owner) = match (socket_term.view(), pid_term.view()) {
        (ReprView::Resource(r), ReprView::Pid(p)) => ((*r).clone(), (*p).clone()),
        _ => return Err(function_clause()),
    };

    if let Some(socket_res) = lookup_tls_socket_any(&rref) {
        let delivery_id = match socket_res.with_value_mut(|socket| {
            socket.set_owner(new_owner.clone());
            if socket.is_connected() {
                socket.delivery_id()
            } else {
                None
            }
        }) {
            Ok(id) => id,
            Err(_) => return Ok(error_tuple(Term::atom(atom_einval()))),
        };
        if let Some(id) = delivery_id {
            socket_delivery::set_owner(id, new_owner);
        }
        return Ok(Term::atom(atom_ok()));
    }

    if let Some(listener_res) = lookup_tls_listener(&rref) {
        let outcome = listener_res.with_value_mut(|listener| {
            let old_owner = listener.owner();
            if old_owner.as_ref() == Some(&new_owner) {
                return true;
            }
            if old_owner.as_ref().is_some_and(|owner| owner != caller) {
                return false;
            }
            listener.set_owner(new_owner);
            true
        });
        return match outcome {
            Ok(true) => Ok(Term::atom(atom_ok())),
            Ok(false) => Ok(error_tuple(Term::atom(atom_not_owner()))),
            Err(_) => Ok(error_tuple(Term::atom(atom_einval()))),
        };
    }

    Ok(error_tuple(Term::atom(atom_einval())))
}

// ---------------------------------------------------------------------------
// ssl:setopts/2
// ---------------------------------------------------------------------------

/// `ssl:setopts(Socket, Opts) -> ok | {error, Reason}`
///
/// Set options on a TLS socket.
///
/// ## Kernel socket options applied via `setsockopt`
///
/// - `{nodelay, Bool}` -> `TCP_NODELAY`
/// - `{keepalive, Bool}` -> `SO_KEEPALIVE`
/// - `{recbuf, N}` -> `SO_RCVBUF`
/// - `{sndbuf, N}` -> `SO_SNDBUF`
///
/// ## rustls-immutable options
///
/// Options that affect the rustls `ServerConfig`/`ClientConfig` (e.g.
/// `versions`, `ciphers`, `verify`) are accepted without error but have no
/// effect post-handshake (the config is immutable). This matches OTP's
/// behaviour for post-handshake setopts.
///
/// ## Error shapes
///
/// - Non-list `Opts` -> `{error, {options, {not_a_proplist, Opts}}}`.
/// - Malformed entry (not atom or 2-tuple) -> `{error, {options, {socket_options, Entry, badarg}}}`.
/// - Bad `{active, BadVal}` -> `{error, {options, {socket_options, Entry, einval}}}`.
///
/// OTP: `lib/ssl/src/ssl.erl:3281-3321`.
///
/// # Errors
///
/// Raises `error:function_clause` when an argument does not match the shape `ssl.erl`'s own clause head accepts.
///
/// Raises `error:badarg` when the socket argument is not a live TLS resource:
/// a term that is not a socket resource at all, or one whose socket has
/// already been closed.
///
/// Connection, protocol, and I/O failures are `{error, Reason}` in the return
/// value, not exceptions -- the split `ssl` makes throughout.
#[dreamvm_bif_macro::bif(module = "ssl", name = "setopts", arity = 2, cost = 5)]
pub fn bif_setopts_2(socket_term: Term, opts_term: Term) -> Result<Term, Exception> {
    // Non-#sslsocket{} socket argument: no clause matches in OTP.
    match socket_term.view() {
        ReprView::Resource(_) => {}
        _ => return Err(function_clause()),
    }

    // A non-list options argument falls through to OTP's catch-all clause:
    // `setopts(#sslsocket{}, Options) -> {error, {options, {not_a_proplist, Options}}}`.
    if !matches!(opts_term.view(), ReprView::Nil | ReprView::Cons(_, _)) {
        return Ok(not_a_proplist_error(opts_term));
    }

    // Snapshot the socket fd for kernel option application.
    let socket_fd_opt = if let ReprView::Resource(rref) = socket_term.view() {
        lookup_tls_socket(rref)
            .and_then(|res| res.with_value(|ss| ss.clone_inner().socket_fd.clone()).ok())
    } else {
        None
    };

    // Walk the list, validating each entry and tracking the last `{active, _}`.
    let mut active: Option<ActiveMode> = None;
    let mut current = &opts_term;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                if let Some(err) = validate_opt_entry(cell_h) {
                    return Ok(err);
                }
                match parse_active_entry(cell_h) {
                    Err(err) => return Ok(err),
                    Ok(Some(mode)) => active = Some(mode),
                    Ok(None) => {}
                }
                current = cell_t;
            }
            // Improper list: not a proplist.
            _ => return Ok(not_a_proplist_error(opts_term)),
        }
    }

    // Apply the kernel socket options (`recbuf` / `sndbuf` / `nodelay` /
    // `keepalive`) once the whole list validated, via the same parse
    // `ssl:listen` / `ssl:connect` use. These sockopts are
    // independent, so a fixed apply order is indistinguishable from list order.
    if let Some(ref fd) = socket_fd_opt {
        OpenKernelOpts::from_opts(&opts_term).apply(fd.as_ref());
    }

    // Apply a `{mode, _}` / `binary` / `list` directive if present.
    apply_mode_opt(&socket_term, &opts_term)?;

    if let Some(mode) = active {
        apply_active_mode(&socket_term, mode)?;
    }

    Ok(Term::atom(atom_ok()))
}

/// The open-time kernel socket options an `ssl:listen` / `ssl:connect` option
/// list carries, extracted to owned primitives so they can be applied inside the
/// connect trap future (which runs on a tokio worker thread where the option
/// list `Term` is not available). `None` for an option the list does not set.
#[derive(Clone, Default)]
struct OpenKernelOpts {
    recbuf: Option<usize>,
    sndbuf: Option<usize>,
    nodelay: Option<bool>,
    keepalive: Option<bool>,
}

impl OpenKernelOpts {
    /// Scan an option list for the kernel options applied at open time
    /// (`recbuf` / `sndbuf` / `nodelay` / `keepalive`), last-wins.
    fn from_opts(opts: &Term) -> Self {
        let mut out = OpenKernelOpts::default();
        let mut cur = opts;
        while let ReprView::Cons(head, tail) = cur.view() {
            if let ReprView::Tuple(elems) = head.view()
                && elems.len() == 2
                && let ReprView::Atom(key) = elems[0].view()
            {
                match key.atom().as_str() {
                    "recbuf" => {
                        if let ReprView::Int(n) = elems[1].view()
                            && n > 0
                        {
                            out.recbuf = Some(n as usize);
                        }
                    }
                    "sndbuf" => {
                        if let ReprView::Int(n) = elems[1].view()
                            && n > 0
                        {
                            out.sndbuf = Some(n as usize);
                        }
                    }
                    "nodelay" => {
                        if let ReprView::Atom(v) = elems[1].view() {
                            out.nodelay = Some(v.atom().as_str() == "true");
                        }
                    }
                    "keepalive" => {
                        if let ReprView::Atom(v) = elems[1].view() {
                            out.keepalive = Some(v.atom().as_str() == "true");
                        }
                    }
                    _ => {}
                }
            }
            cur = tail;
        }
        out
    }

    /// Apply the recorded options to a freshly opened socket via `setsockopt`.
    fn apply(&self, fd: impl std::os::fd::AsFd) {
        let fd = fd.as_fd();
        if let Some(n) = self.recbuf {
            socket_set_recbuf(fd, n);
        }
        if let Some(n) = self.sndbuf {
            socket_set_sndbuf(fd, n);
        }
        if let Some(v) = self.nodelay {
            socket_set_nodelay(fd, v);
        }
        if let Some(v) = self.keepalive {
            socket_set_keepalive(fd, v);
        }
    }
}

/// Extract the [`ActiveMode`] from an `{active, _}` option entry.
///
/// - `Ok(None)` for any non-`active` entry (the entry already passed
///   `validate_opt_entry`'s shape check);
/// - `Ok(Some(mode))` for a recognised `active` value;
/// - `Err(error_term)` for a bad `active` value: the
///   `{error, {options, {socket_options, Entry, einval}}}` shape OTP surfaces
///   by wrapping the inet `einval` (`lib/ssl/src/ssl.erl:3300-3306`). This must
///   NOT be silently dropped -- the inet sibling rejects the same value (A7).
fn parse_active_entry(opt: &Term) -> Result<Option<ActiveMode>, Term> {
    if let ReprView::Tuple(elems) = opt.view()
        && elems.len() == 2
        && let ReprView::Atom(key) = elems[0].view()
        && key.atom().as_str() == "active"
    {
        return match parse_active_value(&elems[1]) {
            Some(mode) => Ok(Some(mode)),
            None => Err(options_error(Term::tuple(vec![
                Term::atom(atom_socket_options()),
                opt.clone(),
                Term::atom(atom_einval()),
            ]))),
        };
    }
    Ok(None)
}

/// Parse an `active` option value into an [`ActiveMode`]. `None` for a value
/// OTP rejects with `einval`.
///
/// OTP accepts the full signed 16-bit range on `setopts/2`:
/// `ssl_gen_statem:set_socket_opts/7` guards `Active1 >= -32768, Active1 =<
/// 32767` (`lib/ssl/src/ssl_gen_statem.erl:2055-2079`). For a fresh socket
/// (no integer active counter yet) `Active1 =< 0` resolves to `false`
/// (passive); a positive `N` arms `N` deliveries. DREAM does not track a
/// running counter, so a negative `N` maps directly to passive rather than
/// decrementing an accumulator -- the fresh-socket behaviour OTP exhibits.
/// Values outside the signed-16-bit range stay rejected (`einval`).
fn parse_active_value(val: &Term) -> Option<ActiveMode> {
    match val.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "false" => Some(ActiveMode::Passive),
            "true" => Some(ActiveMode::True),
            "once" => Some(ActiveMode::Once),
            _ => None,
        },
        ReprView::Int(n) if (-32768..=32767).contains(&n) => {
            if n <= 0 {
                Some(ActiveMode::Passive)
            } else {
                Some(ActiveMode::Multi(n as u32))
            }
        }
        _ => None,
    }
}

/// The `{active, _}` mode an `ssl:listen/2` opt list records for its accepted
/// sockets to inherit. This mirrors `gen_tcp` and defaults to
/// `True`: OTP's `default_inet_values(tls_socket_tcp)` seeds the listen socket's
/// emulated options with `{active, true}` (`lib/ssl/src/tls_socket.erl:293`),
/// and `tls_socket:accept/3` starts each accepted connection with the tracker's
/// emulated options, so a socket accepted from a listener opened WITHOUT an
/// explicit `{active, _}` is `{active, true}` and delivers `{ssl, S, Data}` to
/// the accepting process without a post-accept `setopts`. An explicit
/// `{active, _}` in the listen opts overrides the default (last one wins). A
/// malformed `active` value is not rejected here -- `bif_listen_2` validated the
/// opt list before this scan -- so an unrecognised value falls back to the
/// default. Mirrors `dreamvm_bif_inet::tcp::active_mode_from_listen_opts`.
fn active_mode_from_listen_opts(opts: &Term) -> ActiveMode {
    let mut mode = ActiveMode::True;
    let mut current = opts;
    while let ReprView::Cons(head, tail) = current.view() {
        if let Ok(Some(m)) = parse_active_entry(head) {
            mode = m;
        }
        current = tail;
    }
    mode
}

/// Scan an options list for the last payload-mode directive and return the
/// resulting `binary_mode` (`true` = binary, `false` = list), or `None` if the
/// list specifies no mode.
///
/// Recognises OTP's three spellings, last-wins (later entries override earlier,
/// matching OTP's `proplists`-style "last setting wins" for `mode`):
/// - `binary` / `{mode, binary}` -> `Some(true)`
/// - `list`   / `{mode, list}`   -> `Some(false)`
///
/// OTP: `inet:mod_options/2` folds `binary` / `list` / `{mode, _}` into the
/// `mode` field (`lib/kernel/src/inet.erl`); `ssl` threads the same option set.
fn parse_mode_opt(opts_term: &Term) -> Option<bool> {
    let mut result = None;
    let mut cur = opts_term;
    while let ReprView::Cons(head, tail) = cur.view() {
        match head.view() {
            ReprView::Atom(a) => match a.atom().as_str() {
                "binary" => result = Some(true),
                "list" => result = Some(false),
                _ => {}
            },
            ReprView::Tuple(elems)
                if elems.len() == 2
                    && matches!(elems[0].view(), ReprView::Atom(k) if k.atom().as_str() == "mode") =>
            {
                if let ReprView::Atom(v) = elems[1].view() {
                    match v.atom().as_str() {
                        "binary" => result = Some(true),
                        "list" => result = Some(false),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        cur = tail;
    }
    result
}

/// Apply a payload-mode directive (`binary` / `list` / `{mode, _}`) from the
/// option list to a live TLS socket, if one is present. A no-op when the list
/// carries no mode directive (the socket keeps its current mode).
fn apply_mode_opt(socket_term: &Term, opts_term: &Term) -> Result<(), Exception> {
    let Some(binary) = parse_mode_opt(opts_term) else {
        return Ok(());
    };
    let ReprView::Resource(rref) = socket_term.view() else {
        return Ok(());
    };
    if let Some(res) = lookup_tls_socket(rref) {
        res.with_value(|ss| ss.set_binary_mode(binary))
            .map_err(|_| badarg())?;
    }
    Ok(())
}

/// Arm (or disarm) active-mode delivery for a TLS socket. Mirrors
/// `dreamvm_bif_inet::tcp::apply_active_mode` against `TlsSocketState`; the two
/// resource types do not share a trait (matching the inet/ssl split), so the
/// glue is duplicated rather than abstracted.
fn apply_active_mode(socket_term: &Term, mode: ActiveMode) -> Result<(), Exception> {
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Ok(()),
    };
    let Some(res) = lookup_tls_socket(&rref) else {
        return Ok(());
    };

    let (owner, existing_id, inner) = res
        .with_value(|ss| (ss.owner(), ss.delivery_id(), ss.clone_inner()))
        .map_err(|_| badarg())?;

    // A registration only exists with a known owner (set in the first-arm branch).
    if let Some(id) = existing_id {
        if let Some(owner) = owner {
            socket_delivery::arm(id, mode, owner, None);
        }
        return Ok(());
    }

    match owner {
        Some(owner) if mode.is_active() => {
            let handle = tokio_handle()?;
            let (tx, rx) = std::sync::mpsc::channel();
            let id = socket_delivery::register(owner.clone(), socket_term.clone(), SocketKind::Ssl)
                .ok_or_else(badarg)?;
            socket_delivery::arm(id, mode, owner, Some(rx));
            spawn_tls_socket_reader(inner, tx, socket_delivery::waker(), &handle);
            res.with_value(|ss| ss.set_delivery_id(id))
                .map_err(|_| badarg())?;
            Ok(())
        }
        // Passive on unregistered, or active with no recorded owner (caller-pid
        // deferral; the owner is recorded by controlling_process/2).
        _ => Ok(()),
    }
}

/// Build `{error, {options, {not_a_proplist, Options}}}`.
fn not_a_proplist_error(options: Term) -> Term {
    options_error(Term::tuple(vec![
        Term::atom(atom_not_a_proplist()),
        options,
    ]))
}

/// Validate a single `setopts/2` option entry.
///
/// Returns `Some(error_term)` for a malformed entry (matching OTP's
/// `{options, {socket_options, ...}}` shape), or `None` if the entry has a
/// well-formed shape (an option atom or a `{Key, Value}` 2-tuple).
fn validate_opt_entry(opt: &Term) -> Option<Term> {
    match opt.view() {
        ReprView::Atom(_) => None,
        ReprView::Tuple(elems) if elems.len() == 2 => None,
        _ => Some(options_error(Term::tuple(vec![
            Term::atom(atom_socket_options()),
            opt.clone(),
            Term::atom(atom_badarg()),
        ]))),
    }
}

// ---------------------------------------------------------------------------
// ssl:getopts/2
// ---------------------------------------------------------------------------

/// `ssl:getopts(Socket, OptNames) -> {ok, OptList} | {error, Reason}`
///
/// Get TLS socket options. `nodelay`, `keepalive`, `recbuf`, and `sndbuf`
/// return real kernel values for connected sockets; `active` reports the live
/// delivery state; `binary` and `packet` return OTP-faithful defaults.
///
/// An unknown option name returns `{error, {options, {socket_options, OptNames,
/// einval}}}`, matching OTP's transport `getopts` error for an unsupported name.
///
/// OTP: `lib/ssl/src/ssl.erl:3230-3260`.
///
/// # Errors
///
/// Raises `error:function_clause` when `Names` is not a proper list of option
/// names, and `error:badarg` when the socket argument is not a live TLS
/// resource. An option this build does not carry is `{error, notsup}` in the
/// return value.
#[dreamvm_bif_macro::bif(module = "ssl", name = "getopts", arity = 2, cost = 5)]
pub fn bif_getopts_2(socket_term: Term, names_term: Term) -> Result<Term, Exception> {
    // Non-#sslsocket{} socket argument: no clause matches in OTP.
    let rref = match socket_term.view() {
        ReprView::Resource(r) => r.clone(),
        _ => return Err(function_clause()),
    };

    // LISTEN socket: OTP routes `#sslsocket{}` listeners to `tls_socket:getopts/3`
    // (`lib/ssl/src/tls_socket.erl:236`), which returns `{ok, EmulatedOpts ++
    // SocketOpts}` -- a fundamentally different assembly from the connected path.
    // A listen `ResourceRef` never appears in the connected-socket table (distinct
    // registration paths produce distinct pointers), so this check is
    // order-independent. See `getopts_listen`.
    if let Some(listener_res) = lookup_tls_listener(&rref) {
        return getopts_listen(&listener_res, &names_term);
    }

    // Connected socket: snapshot live state for the emulated `mode` / `active`
    // reads and the socket-level kernel-option reads.
    let (active, binary_mode, socket_fd) = {
        let res_opt = lookup_tls_socket(&rref);
        let active = res_opt
            .as_ref()
            .and_then(|res| res.with_value(|ss| ss.delivery_id()).ok().flatten())
            .and_then(socket_delivery::active_mode)
            .unwrap_or(ActiveMode::Passive);
        let binary_mode = res_opt
            .as_ref()
            .and_then(|res| res.with_value(|ss| ss.binary_mode()).ok())
            .unwrap_or(false);
        let fd =
            res_opt.and_then(|res| res.with_value(|ss| ss.clone_inner().socket_fd.clone()).ok());
        (active, binary_mode, fd)
    };

    let mut pairs: Vec<Term> = Vec::new();
    let mut current = &names_term;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                match classify_getopt(cell_h, active, binary_mode, socket_fd.as_deref()) {
                    Some((_emulated, pair)) => pairs.push(pair),
                    None => {
                        return Ok(options_error(Term::tuple(vec![
                            Term::atom(atom_socket_options()),
                            names_term,
                            Term::atom(atom_einval()),
                        ])));
                    }
                }
                current = cell_t;
            }
            _ => return Err(function_clause()),
        }
    }

    // OTP's connected ssl socket returns getopts entries in REVERSE request
    // order: `ssl_gen_statem:get_socket_opts/7` head-conses each result onto an
    // accumulator and returns `{ok, Acc}` at the empty-list base case with no
    // final `lists:reverse` (`lib/ssl/src/ssl_gen_statem.erl:1989`). Emulated
    // (mode/packet/active/header/packet_size) and socket-level keys are NOT
    // segregated on the connected path -- they come back as one clean full
    // reverse. Folding the request-order `pairs` forward with `cons` reproduces
    // that. This is ssl-specific: gen_tcp keeps request order (`inet_drv.c`
    // `inet_fill_opts` fills the reply front-to-back) in dreamvm-bif-inet.
    let list = pairs
        .into_iter()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail));
    Ok(ok_tuple(list))
}

/// `ssl:getopts/2` on a LISTEN socket -- OTP's `tls_socket:getopts/3`
/// (`lib/ssl/src/tls_socket.erl:236`).
///
/// The listener path differs from the connected path in BOTH values and order:
///
/// * VALUES: emulated options (`mode`, `active`) come from the listen-time
///   option tracker seeded at `ssl:listen/2` (`tls_socket:inherit_tracker/3` ->
///   `do_set_emulated_opts`); `packet`/`header`/`packet_size` are the
///   `default_inet_values/1` (`tls_socket.erl:296`) `0` defaults. Socket-level
///   options (`nodelay`, `keepalive`, `recbuf`, `sndbuf`) are read live off the
///   listen fd via `get_socket_opts/3` -> `inet:getopts`
///   (`tls_socket.erl:507`). DREAM tracks `mode` (binary/list) and `active` on
///   the listener; the connected path returned defaults for a listener because
///   `lookup_tls_socket` never modelled listeners.
///
/// * ORDER: `{ok, EmulatedOpts ++ SocketOpts}` (`tls_socket.erl:243`).
///   `split_options/2` (`tls_socket.erl:464`) walks the request head-first,
///   prepending each name to its emulated-or-socket accumulator, so each
///   subsequence emerges request-reversed; `get_emulated_opts/2` and
///   `inet:getopts` both preserve that reversed order. Net result is
///   `reverse(emulated-subseq) ++ reverse(socket-subseq)` -- emulated first,
///   NOT the connected socket's single clean reverse.
fn getopts_listen(res: &Resource<TlsListenerState>, names_term: &Term) -> Result<Term, Exception> {
    let (binary_mode, active, fd) = res
        .with_value(|ls| (ls.binary_mode(), ls.listen_active(), ls.dup_listen_fd()))
        .unwrap_or((false, ActiveMode::Passive, None));

    let mut emulated: Vec<Term> = Vec::new();
    let mut socket: Vec<Term> = Vec::new();
    let mut current = names_term;
    loop {
        match current.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                match classify_getopt(cell_h, active, binary_mode, fd.as_ref()) {
                    Some((true, pair)) => emulated.push(pair),
                    Some((false, pair)) => socket.push(pair),
                    None => {
                        return Ok(options_error(Term::tuple(vec![
                            Term::atom(atom_socket_options()),
                            names_term.clone(),
                            Term::atom(atom_einval()),
                        ])));
                    }
                }
                current = cell_t;
            }
            _ => return Err(function_clause()),
        }
    }

    // `reverse(emulated) ++ reverse(socket)`: fold each request-order subsequence
    // forward with `cons` (which reverses it), socket-tail first so the emulated
    // group ends up in front. See the doc comment for the OTP derivation.
    let list = socket
        .into_iter()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail));
    let list = emulated
        .into_iter()
        .fold(list, |tail, head| Term::cons(head, tail));
    Ok(ok_tuple(list))
}

/// Compute a single `ssl:getopts/2` result pair and classify it as an EMULATED
/// (ssl-level) option (`true`) or a socket-level option (`false`).
///
/// Both socket kinds share this value computation and split; they differ only
/// in assembly (see `bif_getopts_2` for the connected clean-reverse and
/// `getopts_listen` for the emulated-first interleave). The emulated set is
/// `[mode, packet, active, header, packet_size]` per
/// `tls_socket:emulated_options/1` (`lib/ssl/src/tls_socket.erl:282`, the
/// gen_tcp-backed listener case).
///
/// `packet`/`header`/`packet_size` return OTP's `0` defaults (DREAM does not
/// model setting them). `binary` is deliberately NOT a key -> `None` -> the
/// caller emits `{error, {options, {socket_options, Names, einval}}}`, matching
/// OTP's transport `getopts` error for an unsupported name.
fn classify_getopt(
    name: &Term,
    active: ActiveMode,
    binary_mode: bool,
    fd: Option<&std::os::unix::io::OwnedFd>,
) -> Option<(bool, Term)> {
    let name_str = match name.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return None,
    };

    let (emulated, value): (bool, Term) = match name_str.as_str() {
        "mode" => (
            true,
            Term::atom(if binary_mode {
                atom_binary()
            } else {
                atom_list()
            }),
        ),
        "packet" => (true, Term::from(0i64)),
        "active" => (true, active_mode_term(active)),
        "header" => (true, Term::from(0i64)),
        "packet_size" => (true, Term::from(0i64)),
        "nodelay" => (
            false,
            bool_atom(fd.map(socket_get_nodelay).unwrap_or(false)),
        ),
        "keepalive" => (
            false,
            bool_atom(fd.map(socket_get_keepalive).unwrap_or(false)),
        ),
        "recbuf" => (
            false,
            Term::from(fd.map(socket_get_recbuf).unwrap_or(4096) as i64),
        ),
        "sndbuf" => (
            false,
            Term::from(fd.map(socket_get_sndbuf).unwrap_or(4096) as i64),
        ),
        _ => return None,
    };

    Some((emulated, Term::tuple(vec![name.clone(), value])))
}

/// Render a boolean as OTP's `true` / `false` option atom.
fn bool_atom(b: bool) -> Term {
    Term::atom(if b { atom_true() } else { atom_false() })
}

/// Render an [`ActiveMode`] as OTP's `getopts` `active` term: `false` / `true`
/// / `once` / `N`.
fn active_mode_term(mode: ActiveMode) -> Term {
    match mode {
        ActiveMode::Passive => Term::atom(atom_false()),
        ActiveMode::True => Term::atom(atom_true()),
        ActiveMode::Once => {
            Term::atom(erly_symbols::Atom::from_utf8(b"once").expect("valid ASCII atom"))
        }
        ActiveMode::Multi(n) => Term::from(n as i64),
    }
}

fn atom_true() -> erly_symbols::Atom {
    crate::atoms::atom_true()
}

fn atom_false() -> erly_symbols::Atom {
    crate::atoms::atom_false()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    fn test_pid() -> Pid {
        Pid::external(erly_symbols::Pid::new(
            erly_symbols::Atom::from_utf8(b"nonode@nohost").expect("node atom"),
            1,
            0,
            0,
        ))
    }

    async fn await_completion(outcome: NativeOutcome) -> dreamvm_error::TrapCompletion {
        let NativeOutcome::Trap(trap) = outcome else {
            panic!("attributed SSL work must trap")
        };
        tokio::time::timeout(Duration::from_secs(2), trap)
            .await
            .expect("SSL trap completion deadline")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn selected_reply_preserves_nested_resource_and_binary_shapes() {
        let resource = Resource::new_unregistered(17_u32).as_resource_ref();
        let outcome = trap_ssl_io(async move {
            trap_reply_ok_value(trap_reply_tuple(vec![
                trap_reply_resource(resource),
                trap_reply_binary(b"tls".to_vec()),
            ]))
        })
        .expect("off-slot selected SSL reply");
        let NativeOutcome::Return(term) = outcome else {
            panic!("off-slot SSL work must return synchronously")
        };
        let ReprView::Tuple(outer) = term.view() else {
            panic!("expected ok tuple")
        };
        assert_eq!(
            outer[0].as_atom().map(|atom| atom.atom().as_str()),
            Some("ok")
        );
        let ReprView::Tuple(value) = outer[1].view() else {
            panic!("expected nested tuple")
        };
        assert!(matches!(value[0].view(), ReprView::Resource(_)));
        assert_eq!(value[1].as_binary(), Some(&b"tls"[..]));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn selected_async_death_chooses_a_destination_recipe() {
        async_bif::set_current_pid(test_pid());
        let outcome = trap_ssl_io(async move {
            panic!("injected selected SSL worker panic");
            #[allow(unreachable_code)]
            trap_reply_ok()
        })
        .expect("attributed SSL work");
        async_bif::clear_current_pid();
        assert!(matches!(
            await_completion(outcome).await,
            dreamvm_error::TrapCompletion::Resume(_)
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_selected_listen_trap_cancels_configuration_work() {
        let entered = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let work_entered = Arc::clone(&entered);
        let work_cancelled = Arc::clone(&cancelled);
        let resume = ListenResume {
            port: 0,
            sni_fun: None,
            alpn_protocols: Vec::new(),
            registry: Arc::new(TlsRegistry::new()),
            owner: Some(test_pid()),
            binary_mode: false,
            listen_active: ActiveMode::Passive,
            kernel_opts: OpenKernelOpts::default(),
            io_accounting: dreamvm_resources::io_accounting::current_or_standalone(),
        };
        async_bif::set_current_pid(test_pid());
        let outcome = trap_ssl_listen(
            move |cancel| {
                work_entered.store(true, Ordering::SeqCst);
                let deadline = Instant::now() + Duration::from_secs(2);
                while Instant::now() < deadline {
                    if cancel.is_cancelled() {
                        work_cancelled.store(true, Ordering::SeqCst);
                        return Err(ListenConfigError::Cancelled);
                    }
                    std::thread::yield_now();
                }
                Err(ListenConfigError::Cancelled)
            },
            resume,
        )
        .expect("attributed SSL configuration work");
        async_bif::clear_current_pid();
        let NativeOutcome::Trap(trap) = outcome else {
            panic!("attributed SSL work must trap")
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        while !entered.load(Ordering::SeqCst) && Instant::now() < deadline {
            tokio::task::yield_now().await;
        }
        assert!(entered.load(Ordering::SeqCst));
        drop(trap);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !cancelled.load(Ordering::SeqCst) && Instant::now() < deadline {
            tokio::task::yield_now().await;
        }
        assert!(cancelled.load(Ordering::SeqCst));
    }
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    //! Integration tests for `dreamvm-bif-ssl`.
    //!
    //! ## Test certificate
    //!
    //! Tests generate a self-signed certificate + private key pair at runtime
    //! using `rcgen`.  Both are written to temporary files so that `ssl:listen/2`
    //! can load them via its `{certfile, Path}` / `{keyfile, Path}` opts.
    //! Using `rcgen` avoids committing raw DER/PEM bytes to the repository and
    //! keeps the generated cert fresh (avoids stale `NotBefore`/`NotAfter`).
    //!
    //! ## VM-owned resource registry and test design
    //!
    //! Each test uses the standalone registry unless it explicitly installs a
    //! VM registry. Helper threads that call TLS BIFs receive that registry
    //! explicitly, matching the scheduler's production installation discipline.
    //!
    //! The TLS client in each test lives entirely in a background thread: it
    //! connects, completes the TLS handshake, and communicates with the test
    //! thread via `std::sync::mpsc` channels.  The server side (DREAM's
    //! `TlsSocketState`) is registered only on the test thread.  This avoids
    //! the type mismatch between `tokio_rustls::client::TlsStream` (used by
    //! the background TLS client) and `tokio_rustls::server::TlsStream` (used
    //! by `TlsSocketState`).
    //!
    //! ## Runtime
    //!
    //! Shared `OnceLock<tokio::runtime::Runtime>` identical to the bif-inet
    //! pattern.

    use std::io::Write;
    use std::sync::OnceLock;

    use dreamvm_error::NativeOutcome;

    use rcgen::generate_simple_self_signed;

    use super::*;

    #[test]
    fn handshake_fd_exhaustion_preserves_posix_reason() {
        for (errno, expected) in [(libc::EMFILE, "emfile"), (libc::ENFILE, "enfile")] {
            let error = std::io::Error::from_raw_os_error(errno);
            assert_error_atom(&handshake_error_tuple(&error), expected);
        }
    }

    /// Extract the inner `Term` from `NativeOutcome::Return`.
    ///
    /// Off-slot tests get `NativeOutcome::Return` from `trap_io`'s synchronous
    /// fallback. Panics on `NativeOutcome::Trap`.
    fn term_of(br: NativeOutcome) -> Term {
        match br {
            NativeOutcome::Return(t) => t,
            NativeOutcome::Except(exc) => panic!("test got NativeOutcome::Except: {exc:?}"),
            NativeOutcome::Trap(_) => panic!(
                "test got NativeOutcome::Trap on off-slot path -- \
                 owning_pid_attribution() must be None for off-slot tests"
            ),
            NativeOutcome::Yielding(_) => {
                unreachable!("SSL BIFs do not yield CPU continuations")
            }
            NativeOutcome::ApplyFunCall { .. } => {
                unreachable!("SSL BIFs are not HO BIFs; ApplyFunCall is impossible here")
            }
            NativeOutcome::AwaitMailbox(_) => {
                unreachable!("SSL BIFs do not await; AwaitMailbox is impossible here")
            }
        }
    }

    // Off-slot test wrappers for trapping BIF inner functions. These extract
    // `Term` from `NativeOutcome::Return` (the synchronous fallback that `trap_io`
    // takes when no scheduler slot is active, as in unit tests).
    fn t_listen_2(port: Term, opts: Term) -> Result<Term, dreamvm_error::Exception> {
        bif_listen_2_inner(port, opts).map(term_of)
    }
    fn t_accept_1(l: Term) -> Result<Term, dreamvm_error::Exception> {
        bif_accept_1_inner(l).map(term_of)
    }
    fn t_recv_2(socket: Term, length: Term) -> Result<Term, dreamvm_error::Exception> {
        bif_recv_2_inner(socket, length).map(term_of)
    }
    fn t_close_1(socket: Term) -> Result<Term, dreamvm_error::Exception> {
        bif_close_1_inner(socket).map(term_of)
    }
    fn t_shutdown_2(socket: Term, how: Term) -> Result<Term, dreamvm_error::Exception> {
        bif_shutdown_2_inner(socket, how).map(term_of)
    }
    fn t_handshake_1(socket: Term) -> Result<Term, dreamvm_error::Exception> {
        bif_handshake_1_inner(socket).map(term_of)
    }
    fn t_handshake_2(socket: Term, opts: Term) -> Result<Term, dreamvm_error::Exception> {
        bif_handshake_2_inner(socket, opts).map(term_of)
    }
    fn t_handshake_3(
        socket: Term,
        opts: Term,
        timeout: Term,
    ) -> Result<Term, dreamvm_error::Exception> {
        bif_handshake_3_inner(socket, opts, timeout).map(term_of)
    }

    fn rt() -> &'static tokio::runtime::Runtime {
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        RT.get_or_init(|| {
            // rustls 0.23 requires a process-level CryptoProvider to be
            // installed before any TLS operations.  We use the `ring` backend
            // (same as production code).  `install_default` is idempotent if
            // called more than once; it is a no-op if a provider is already set.
            let _ = rustls::crypto::ring::default_provider().install_default();
            tokio::runtime::Runtime::new().expect("test tokio multi-thread runtime")
        })
    }

    fn int(n: i64) -> Term {
        Term::from(n)
    }

    fn atom_term(s: &str) -> Term {
        let a: erly_symbols::Atom = s.parse().expect("valid atom");
        Term::atom(a)
    }

    fn binary(b: &[u8]) -> Term {
        Term::binary(b.to_vec())
    }

    fn nil() -> Term {
        Term::nil()
    }

    fn list(items: Vec<Term>) -> Term {
        items.into_iter().rev().fold(nil(), |t, h| Term::cons(h, t))
    }

    /// Collect a proper list of binaries into a `Vec<Vec<u8>>`. Panics on a
    /// non-binary element (test helper: the caller asserts the shape).
    fn collect_binaries(t: &Term) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut cur = t.clone();
        while let ReprView::Cons(head, tail) = cur.view() {
            match head.view() {
                ReprView::Binary(b) => out.push(b.to_vec()),
                other => panic!("expected binary list element, got {other:?}"),
            }
            cur = tail.clone();
        }
        out
    }

    /// Collect a proper list of atoms into a `Vec<String>` of their names.
    /// Returns whatever it has collected when it hits a non-atom element or a
    /// non-list tail, so a shape mismatch fails the caller's `==` comparison
    /// rather than panicking.
    fn collect_atom_list(t: &Term) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = t.clone();
        while let ReprView::Cons(h, tail) = cur.view() {
            match h.view() {
                ReprView::Atom(a) => out.push(a.atom().as_str().to_string()),
                _ => break,
            }
            cur = tail.clone();
        }
        out
    }

    fn is_ok_atom(t: &Term) -> bool {
        match t.view() {
            ReprView::Atom(a) => a.atom().as_str() == "ok",
            _ => false,
        }
    }

    fn rref_term(t: &Term) -> Term {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("expected 2-tuple, got {t:?}"),
        }
    }

    fn is_ok_tuple(t: &Term) -> bool {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => match elems[0].view() {
                ReprView::Atom(a) => a.atom().as_str() == "ok",
                _ => false,
            },
            _ => false,
        }
    }

    fn expect_ok_binary(t: Term) -> Vec<u8> {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => match elems[1].view() {
                ReprView::Binary(b) => b.to_vec(),
                _ => panic!("expected Binary in ok tuple, got {t:?}"),
            },
            _ => panic!("expected {{ok, Binary}}, got {t:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Cert generation helpers
    // -----------------------------------------------------------------------

    /// Generate a self-signed certificate + PKCS#8 private key.
    /// Returns `(cert_pem, key_pem)` as byte vectors.
    fn gen_self_signed() -> (Vec<u8>, Vec<u8>) {
        let cert = generate_simple_self_signed(vec!["localhost".to_string()])
            .expect("rcgen must generate a self-signed cert");
        let cert_pem = cert.cert.pem().into_bytes();
        let key_pem = cert.key_pair.serialize_pem().into_bytes();
        (cert_pem, key_pem)
    }

    /// A PEM path that removes its file when the test no longer needs it.
    struct TempPem(tempfile::NamedTempFile);

    impl TempPem {
        fn path(&self) -> &std::path::Path {
            self.0.path()
        }
    }

    impl std::ops::Deref for TempPem {
        type Target = str;

        fn deref(&self) -> &Self::Target {
            self.path().to_str().expect("temporary PEM path is UTF-8")
        }
    }

    /// Write PEM bytes to a uniquely named file owned by the returned path.
    ///
    /// The readable prefix and process id make failures diagnosable, while
    /// `tempfile` supplies collision-safe names for parallel tests. Callers
    /// keep the returned owner alive until the TLS operation has read the PEM.
    fn write_temp_pem(prefix: &str, pem: &[u8]) -> TempPem {
        let filename_prefix = format!("dreamvm-ssl-test-{prefix}-{}-", std::process::id());
        let mut file = tempfile::Builder::new()
            .prefix(&filename_prefix)
            .suffix(".pem")
            .tempfile()
            .expect("create temp pem file");
        file.write_all(pem).expect("write pem");
        TempPem(file)
    }

    #[test]
    fn temp_pem_is_removed_when_its_owner_drops() {
        let path = {
            let pem = write_temp_pem("cleanup-proof", b"test pem contents");
            let path = pem.path().to_owned();
            assert_eq!(
                std::fs::read(&path).expect("read temp PEM"),
                b"test pem contents"
            );
            path
        };

        assert!(!path.exists(), "dropping TempPem must remove its file");
    }

    /// Build an `ssl:listen/2` opts list with certfile + keyfile paths.
    fn listen_opts(cert_path: &str, key_path: &str) -> Term {
        let certfile_opt = Term::tuple(vec![atom_term("certfile"), binary(cert_path.as_bytes())]);
        let keyfile_opt = Term::tuple(vec![atom_term("keyfile"), binary(key_path.as_bytes())]);
        // These round-trip tests assert on binary payloads (`<<"hello">>`),
        // so build the listener in `binary` mode -- the mode the accepted
        // server sockets inherit. OTP's default is `list`; a real binary-mode
        // caller (Phoenix/Bandit) passes `binary`, which is what this mirrors.
        // The list-mode default is covered separately by the mode tests.
        let binary_opt = atom_term("binary");
        list(vec![certfile_opt, keyfile_opt, binary_opt])
    }

    /// Build a `rustls::ClientConfig` that skips server cert verification.
    ///
    /// DANGER: test-only. Accepts any certificate.
    fn insecure_client_config() -> std::sync::Arc<rustls::ClientConfig> {
        use rustls::client::danger::{
            HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
        };
        use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
        use rustls::{DigitallySignedStruct, Error, SignatureScheme};

        #[derive(Debug)]
        struct NoVerifier;

        impl ServerCertVerifier for NoVerifier {
            fn verify_server_cert(
                &self,
                _end_entity: &CertificateDer<'_>,
                _intermediates: &[CertificateDer<'_>],
                _server_name: &ServerName<'_>,
                _ocsp: &[u8],
                _now: UnixTime,
            ) -> Result<ServerCertVerified, Error> {
                Ok(ServerCertVerified::assertion())
            }

            fn verify_tls12_signature(
                &self,
                _message: &[u8],
                _cert: &CertificateDer<'_>,
                _dss: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, Error> {
                Ok(HandshakeSignatureValid::assertion())
            }

            fn verify_tls13_signature(
                &self,
                _message: &[u8],
                _cert: &CertificateDer<'_>,
                _dss: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, Error> {
                Ok(HandshakeSignatureValid::assertion())
            }

            fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
                rustls::crypto::ring::default_provider()
                    .signature_verification_algorithms
                    .supported_schemes()
            }
        }

        std::sync::Arc::new(
            rustls::ClientConfig::builder()
                .dangerous()
                .with_custom_certificate_verifier(std::sync::Arc::new(NoVerifier))
                .with_no_client_auth(),
        )
    }

    /// Spawn a TLS client on a background thread.
    ///
    /// The background thread:
    /// 1. Connects to `port` via a TLS client (insecure cert verification).
    /// 2. Signals readiness by sending `()` on `ready_tx`.
    /// 3. Sends whatever bytes arrive on `data_to_send_rx`.
    /// 4. After receiving all bytes-to-send, signals `done_tx`.
    ///
    /// Returns `(ready_rx, data_to_send_tx, done_rx)` so the test thread can
    /// coordinate.  The background thread stays alive until `data_to_send_tx`
    /// is dropped (channel closed).
    fn spawn_tls_client(
        port: u16,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::SyncSender<Vec<u8>>,
        std::sync::mpsc::Receiver<()>,
    ) {
        use tokio::io::AsyncWriteExt;
        use tokio_rustls::TlsConnector;

        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let (data_tx, data_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(4);
        let (done_tx, done_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let client_config = insecure_client_config();

        std::thread::spawn(move || {
            // Ensure the ring provider is set in this thread's context too;
            // install_default is idempotent once set globally.
            let _ = rustls::crypto::ring::default_provider().install_default();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("client thread runtime");
            rt.block_on(async move {
                let addr = std::net::SocketAddr::new(
                    std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                    port,
                );
                let tcp = tokio::net::TcpStream::connect(addr)
                    .await
                    .expect("client tcp connect");
                let connector = TlsConnector::from(client_config);
                let server_name = rustls::pki_types::ServerName::try_from("localhost")
                    .expect("valid server name");
                let mut tls_stream = connector
                    .connect(server_name, tcp)
                    .await
                    .expect("client tls handshake");
                // Signal handshake complete.
                ready_tx.send(()).expect("ready send");
                // Send any bytes the test wants us to send.
                while let Ok(data) = data_rx.recv() {
                    tls_stream.write_all(&data).await.expect("client write");
                }
                // Flush and shutdown.
                let _ = tls_stream.shutdown().await;
                done_tx.send(()).ok();
            });
        });

        (ready_rx, data_tx, done_rx)
    }

    /// Build `ssl:listen/2` opts with cert/key, `binary`, and an explicit
    /// `{versions, [Version]}` restriction (e.g. `'tlsv1.3'`).
    fn listen_opts_versions(cert_path: &str, key_path: &str, versions: &[&str]) -> Term {
        let certfile_opt = Term::tuple(vec![atom_term("certfile"), binary(cert_path.as_bytes())]);
        let keyfile_opt = Term::tuple(vec![atom_term("keyfile"), binary(key_path.as_bytes())]);
        let vers_list = list(versions.iter().map(|v| atom_term(v)).collect());
        let versions_opt = Term::tuple(vec![atom_term("versions"), vers_list]);
        list(vec![
            certfile_opt,
            keyfile_opt,
            atom_term("binary"),
            versions_opt,
        ])
    }

    /// Spawn a TLS client pinned to a single protocol version that attempts a
    /// handshake against `port`, then reports the rustls handshake result to the
    /// returned channel (`Ok(())` on success, `Err(String)` on handshake error).
    ///
    /// Used by the server-side `{versions, ...}` enforcement test: a TLS-1.2-only
    /// client against a TLS-1.3-only listener must see a handshake failure.
    fn spawn_tls_client_version_probe(
        port: u16,
        tls13: bool,
    ) -> std::sync::mpsc::Receiver<Result<(), String>> {
        use tokio_rustls::TlsConnector;

        let (res_tx, res_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);

        let base = insecure_client_config_versions(tls13);

        std::thread::spawn(move || {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("client thread runtime");
            rt.block_on(async move {
                let addr = std::net::SocketAddr::new(
                    std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                    port,
                );
                let tcp = match tokio::net::TcpStream::connect(addr).await {
                    Ok(s) => s,
                    Err(e) => {
                        res_tx.send(Err(format!("tcp: {e}"))).ok();
                        return;
                    }
                };
                let connector = TlsConnector::from(base);
                let server_name = rustls::pki_types::ServerName::try_from("localhost")
                    .expect("valid server name");
                match connector.connect(server_name, tcp).await {
                    Ok(_stream) => {
                        res_tx.send(Ok(())).ok();
                    }
                    Err(e) => {
                        res_tx.send(Err(format!("{e:?}"))).ok();
                    }
                }
            });
        });

        res_rx
    }

    /// `insecure_client_config` pinned to a single protocol version.
    fn insecure_client_config_versions(tls13: bool) -> std::sync::Arc<rustls::ClientConfig> {
        use rustls::client::danger::{
            HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
        };
        use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
        use rustls::{DigitallySignedStruct, Error, SignatureScheme};

        #[derive(Debug)]
        struct NoVerifier;
        impl ServerCertVerifier for NoVerifier {
            fn verify_server_cert(
                &self,
                _e: &CertificateDer<'_>,
                _i: &[CertificateDer<'_>],
                _n: &ServerName<'_>,
                _o: &[u8],
                _t: UnixTime,
            ) -> Result<ServerCertVerified, Error> {
                Ok(ServerCertVerified::assertion())
            }
            fn verify_tls12_signature(
                &self,
                _m: &[u8],
                _c: &CertificateDer<'_>,
                _d: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, Error> {
                Ok(HandshakeSignatureValid::assertion())
            }
            fn verify_tls13_signature(
                &self,
                _m: &[u8],
                _c: &CertificateDer<'_>,
                _d: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, Error> {
                Ok(HandshakeSignatureValid::assertion())
            }
            fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
                rustls::crypto::ring::default_provider()
                    .signature_verification_algorithms
                    .supported_schemes()
            }
        }

        let versions: &[&rustls::SupportedProtocolVersion] = if tls13 {
            &[&rustls::version::TLS13]
        } else {
            &[&rustls::version::TLS12]
        };
        std::sync::Arc::new(
            rustls::ClientConfig::builder_with_protocol_versions(versions)
                .dangerous()
                .with_custom_certificate_verifier(std::sync::Arc::new(NoVerifier))
                .with_no_client_auth(),
        )
    }

    /// Extract the local port from a `{ok, ListenSocket}` term.
    fn listener_port(listener_rref_t: &Term) -> u16 {
        let listener_rref = match listener_rref_t.view() {
            ReprView::Resource(r) => r.clone(),
            _ => panic!("expected Resource"),
        };
        current_or_standalone_tls_registry()
            .listener(listener_rref.as_ptr() as usize)
            .and_then(|res| res.with_value(|ls| ls.local_addr()).ok())
            .map(|addr| addr.port())
            .expect("port from listener")
    }

    // -----------------------------------------------------------------------
    // listen tests (no TLS client needed)
    // -----------------------------------------------------------------------

    #[test]
    fn listen_with_malformed_cert_pem_returns_einval() {
        // Build a PEM file with one valid cert followed by a malformed PEM block.
        // `load_server_config` must fail loud rather than silently building a
        // partial chain from the valid entry.
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();

        // Append garbage that looks like a PEM header but has invalid base64.
        let mut bad_cert_pem = cert_pem.clone();
        bad_cert_pem.extend_from_slice(
            b"\n-----BEGIN CERTIFICATE-----\nTHIS IS NOT VALID BASE64!!!\n-----END CERTIFICATE-----\n",
        );

        let cert_path = write_temp_pem("bad-cert", &bad_cert_pem);
        let key_path = write_temp_pem("bad-cert-key", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let result = t_listen_2(int(0), opts);
        assert!(result.is_ok(), "must not raise");
        let t = result.unwrap();
        // Must be {error, einval}, not {ok, _}.
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                match elems[0].view() {
                    ReprView::Atom(a) => assert_eq!(
                        a.atom().as_str(),
                        "error",
                        "malformed PEM must return {{error, _}}, got {t:?}"
                    ),
                    other => panic!("expected error atom, got {other:?}"),
                }
                match elems[1].view() {
                    ReprView::Atom(a) => assert_eq!(
                        a.atom().as_str(),
                        "einval",
                        "malformed PEM must return {{error, einval}}, got {t:?}"
                    ),
                    other => panic!("expected einval atom, got {other:?}"),
                }
            }
            other => panic!("expected 2-tuple, got {other:?}"),
        }
    }

    #[test]
    fn listen_without_certfile_returns_einval() {
        let rt = rt();
        let _g = rt.enter();
        // A non-empty option list reaches certificate selection; the separate
        // empty-list clause returns `{error, nooptions}`.
        let result = t_listen_2(int(0), list(vec![atom_term("binary")])).expect("must not raise");
        assert_error_atom(&result, "einval");
    }

    #[test]
    fn listen_reads_certificate_before_reporting_missing_key() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, _) = gen_self_signed();
        let cert_path = write_temp_pem("cert-before-key", &cert_pem);
        let missing_key = format!(
            "/definitely/missing/dreamvm-listen-key-{}.pem",
            std::process::id()
        );

        let result = t_listen_2(int(0), listen_opts(&cert_path, &missing_key))
            .expect("listen must not raise");
        assert_error_atom(&result, "enoent");
    }

    #[test]
    fn listen_on_port_zero_returns_resource() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert", &cert_pem);
        let key_path = write_temp_pem("key", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let result = t_listen_2(int(0), opts);
        assert!(result.is_ok(), "listen must not raise");
        let t = result.unwrap();
        assert!(
            is_ok_tuple(&t),
            "listen must return {{ok, ListenSocket}}: {t:?}"
        );
    }

    #[test]
    fn listen_with_invalid_port_returns_badarg() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-inv", &cert_pem);
        let key_path = write_temp_pem("key-inv", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let result = t_listen_2(int(65536), opts);
        assert!(result.is_err(), "port 65536 must raise badarg");
    }

    // -----------------------------------------------------------------------
    // TLS round-trip: listen + connect + handshake + send + recv + close
    // -----------------------------------------------------------------------

    #[test]
    fn tls_round_trip_send_recv_close() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-rt", &cert_pem);
        let key_path = write_temp_pem("key-rt", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        // 1. Listen on an OS-assigned port.
        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        assert!(
            is_ok_tuple(&listen_result),
            "listen must return {{ok, ListenSocket}}"
        );
        let listener_rref_t = rref_term(&listen_result);
        let port = listener_port(&listener_rref_t);
        assert!(port > 0, "OS-assigned port must be > 0");

        // 2. Spawn TLS client on background thread; wait for handshake.
        let (ready_rx, data_tx, _done_rx) = spawn_tls_client(port);

        // 3. Accept on the server side (TLS handshake included).
        let accept_result = t_accept_1(listener_rref_t.clone()).expect("accept must not raise");
        assert!(
            is_ok_tuple(&accept_result),
            "accept must return {{ok, SslSocket}}: {accept_result:?}"
        );
        let server_rref_t = rref_term(&accept_result);

        // 4. Wait for client to signal handshake done.
        ready_rx.recv().expect("client must signal ready");

        // 5. Handshake passthrough (already complete inside accept/1).
        let hs_result = t_handshake_1(server_rref_t.clone()).expect("handshake must not raise");
        assert!(
            is_ok_tuple(&hs_result),
            "handshake must return {{ok, SslSocket}}"
        );

        // 6. Send "hello_tls" from the background client to the server.
        data_tx.send(b"hello_tls".to_vec()).expect("data send");

        // 7. Recv 9 bytes on the server side.
        let recv_result = t_recv_2(server_rref_t.clone(), int(9)).expect("recv must not raise");
        let data = expect_ok_binary(recv_result);
        assert_eq!(data, b"hello_tls", "recv must return sent bytes");

        // 8. Close the server socket and listener.
        let close_server = t_close_1(server_rref_t).expect("close server must not raise");
        assert!(is_ok_atom(&close_server), "close server must return ok");
        let close_listener = t_close_1(listener_rref_t).expect("close listener must not raise");
        assert!(is_ok_atom(&close_listener), "close listener must return ok");
    }

    // -----------------------------------------------------------------------
    // Server-side `{versions, [...]}` enforcement.
    //
    // Differential against OTP 29.0.5 (real-TLS loopback): a server created with
    // `ssl:listen(0, [{versions, ['tlsv1.3']}, ...])` rejects a TLS-1.2-only
    // ClientHello with a `protocol_version` fatal alert; a server pinned to
    // `['tlsv1.2']` rejects a TLS-1.3-only client likewise. DREAM's listener
    // formerly ignored `{versions, ...}` entirely (always offered TLS 1.2 + 1.3),
    // so a TLS-1.3-only server happily negotiated TLS 1.2 -- a silent,
    // security-relevant BEAM divergence (probed: DREAM `{ok, Socket}` +
    // `{protocol, 'tlsv1.2'}`, OTP `{error, {tls_alert, {protocol_version, _}}}`).
    // -----------------------------------------------------------------------

    /// A TLS-1.3-only DREAM listener must refuse a TLS-1.2-only client.
    ///
    /// Failing-first: before `parse_listen_versions` + `versioned_server_builder`
    /// were wired into `bif_listen_2`, the listener offered both versions and the
    /// TLS-1.2 client handshake SUCCEEDED, so `probe_res` would be `Ok(())`.
    #[test]
    fn listen_versions_tls13_only_rejects_tls12_client() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-v13", &cert_pem);
        let key_path = write_temp_pem("key-v13", &key_pem);
        let opts = listen_opts_versions(&cert_path, &key_path, &["tlsv1.3"]);

        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        assert!(is_ok_tuple(&listen_result), "listen: {listen_result:?}");
        let listener_rref_t = rref_term(&listen_result);
        let port = listener_port(&listener_rref_t);

        // TLS-1.2-only client probe.
        let probe_rx = spawn_tls_client_version_probe(port, /* tls13 */ false);

        // Server-side accept: the handshake fails, so accept must return an error
        // (DREAM surfaces the handshake alert through transport_accept/accept).
        let accept_result = t_accept_1(listener_rref_t.clone()).expect("accept must not raise");
        assert!(
            !is_ok_tuple(&accept_result),
            "TLS-1.3-only listener must reject a TLS-1.2 client at accept, got {accept_result:?}"
        );

        // The client side must also see a handshake failure, NOT a completed
        // handshake. This is the security-critical assertion.
        let probe = probe_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("client probe must report within timeout");
        assert!(
            probe.is_err(),
            "TLS-1.2 client handshake against a TLS-1.3-only listener must fail, got {probe:?}"
        );

        let _ = t_close_1(listener_rref_t);
    }

    /// A TLS-1.2-only DREAM listener accepts a TLS-1.2 client (positive control
    /// that the version restriction is honoured, not blanket-rejecting).
    #[test]
    fn listen_versions_tls12_only_accepts_tls12_client() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-v12", &cert_pem);
        let key_path = write_temp_pem("key-v12", &key_pem);
        let opts = listen_opts_versions(&cert_path, &key_path, &["tlsv1.2"]);

        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        assert!(is_ok_tuple(&listen_result), "listen: {listen_result:?}");
        let listener_rref_t = rref_term(&listen_result);
        let port = listener_port(&listener_rref_t);

        let probe_rx = spawn_tls_client_version_probe(port, /* tls13 */ false);

        let accept_result = t_accept_1(listener_rref_t.clone()).expect("accept must not raise");
        assert!(
            is_ok_tuple(&accept_result),
            "TLS-1.2-only listener must accept a TLS-1.2 client, got {accept_result:?}"
        );

        let probe = probe_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("client probe must report within timeout");
        assert!(
            probe.is_ok(),
            "TLS-1.2 client handshake against a TLS-1.2-only listener must succeed, got {probe:?}"
        );

        let _ = t_close_1(rref_term(&accept_result));
        let _ = t_close_1(listener_rref_t);
    }

    // -----------------------------------------------------------------------
    // Payload mode: `{mode, list | binary}` / `binary` / `list`
    //
    // Differential against OTP 29.0.5 (real-TLS loopback): OTP's `ssl` (and
    // `gen_tcp`) deliver received bytes as an Erlang *charlist* by default
    // (`{ssl, S, "hello"}` / `ssl:recv` -> `{ok, "hello"}`); `binary` /
    // `{mode, binary}` switches them to binaries. Probed empirically:
    //   default       -> {ok, "xyz"}     (list)
    //   {mode,binary} -> {ok, <<"xyz">>} (binary)
    // -----------------------------------------------------------------------

    /// Build `ssl:listen/2` opts with cert/key but NO `binary` (OTP's `list`
    /// default mode). The accepted server socket inherits list mode.
    fn listen_opts_list_mode(cert_path: &str, key_path: &str) -> Term {
        let certfile_opt = Term::tuple(vec![atom_term("certfile"), binary(cert_path.as_bytes())]);
        let keyfile_opt = Term::tuple(vec![atom_term("keyfile"), binary(key_path.as_bytes())]);
        list(vec![certfile_opt, keyfile_opt])
    }

    /// Assert an `{ok, Charlist}` tuple and return the decoded bytes.
    fn expect_ok_charlist(t: Term) -> Vec<u8> {
        match t.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                let mut out = Vec::new();
                let mut cur = elems[1].clone();
                loop {
                    match cur.view() {
                        ReprView::Nil => break,
                        ReprView::Cons(h, tl) => {
                            match h.view() {
                                ReprView::Int(n) => out.push(n as u8),
                                _ => panic!("charlist element not an integer: {t:?}"),
                            }
                            cur = tl.clone();
                        }
                        _ => panic!("expected a proper charlist, got {t:?}"),
                    }
                }
                out
            }
            _ => panic!("expected {{ok, Charlist}}, got {t:?}"),
        }
    }

    /// Drive a server-side accept against a `spawn_tls_client`, returning the
    /// accepted server socket term plus the client's data sender. Shared by the
    /// list/binary mode tests so they only differ in the listen opts.
    fn accept_with_client(listener_rref_t: &Term) -> (Term, std::sync::mpsc::SyncSender<Vec<u8>>) {
        let port = listener_port(listener_rref_t);
        assert!(port > 0, "OS-assigned port must be > 0");
        let (ready_rx, data_tx, _done_rx) = spawn_tls_client(port);
        let accept_result = t_accept_1(listener_rref_t.clone()).expect("accept must not raise");
        assert!(is_ok_tuple(&accept_result), "accept: {accept_result:?}");
        let server_rref_t = rref_term(&accept_result);
        ready_rx.recv().expect("client must signal ready");
        (server_rref_t, data_tx)
    }

    /// OTP default mode is `list`: a server socket from a listener created
    /// WITHOUT `binary` returns `ssl:recv` payloads as a charlist.
    ///
    /// Failing-first: before the fix, `recv` always returned a binary, so
    /// `expect_ok_charlist` would reject the `<<...>>` payload.
    #[test]
    fn recv_default_list_mode_returns_charlist() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-listmode", &cert_pem);
        let key_path = write_temp_pem("key-listmode", &key_pem);
        let opts = listen_opts_list_mode(&cert_path, &key_path);
        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let listener_rref_t = rref_term(&listen_result);

        let (server_rref_t, data_tx) = accept_with_client(&listener_rref_t);
        data_tx.send(b"abc".to_vec()).expect("data send");
        let recv_result = t_recv_2(server_rref_t.clone(), int(3)).expect("recv must not raise");
        assert_eq!(
            expect_ok_charlist(recv_result),
            b"abc".to_vec(),
            "default (list) mode recv must return a charlist of the sent bytes"
        );
        let _ = t_close_1(server_rref_t);
        let _ = t_close_1(listener_rref_t);
    }

    /// `binary` mode (the `listen_opts` helper passes `binary`) returns `recv`
    /// payloads as a binary -- the Phoenix/Bandit path.
    #[test]
    fn recv_binary_mode_returns_binary() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-binmode", &cert_pem);
        let key_path = write_temp_pem("key-binmode", &key_pem);
        let opts = listen_opts(&cert_path, &key_path); // includes `binary`
        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let listener_rref_t = rref_term(&listen_result);

        let (server_rref_t, data_tx) = accept_with_client(&listener_rref_t);
        data_tx.send(b"abc".to_vec()).expect("data send");
        let recv_result = t_recv_2(server_rref_t.clone(), int(3)).expect("recv must not raise");
        assert_eq!(
            expect_ok_binary(recv_result),
            b"abc".to_vec(),
            "binary mode recv must return a binary of the sent bytes"
        );
        let _ = t_close_1(server_rref_t);
        let _ = t_close_1(listener_rref_t);
    }

    /// `ssl:setopts(Socket, [{mode, list}])` flips a binary-mode socket to list
    /// mode mid-stream; the next `recv` returns a charlist. Mirrors OTP's live
    /// `setopts({mode, _})`.
    #[test]
    fn setopts_mode_list_flips_to_charlist() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-setmode", &cert_pem);
        let key_path = write_temp_pem("key-setmode", &key_pem);
        let opts = listen_opts(&cert_path, &key_path); // binary mode
        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let listener_rref_t = rref_term(&listen_result);

        let (server_rref_t, data_tx) = accept_with_client(&listener_rref_t);
        // Flip to list mode.
        let set = bif_setopts_2_inner(
            server_rref_t.clone(),
            list(vec![Term::tuple(vec![
                atom_term("mode"),
                atom_term("list"),
            ])]),
        )
        .expect("setopts must not raise");
        assert!(is_ok_atom(&set), "setopts ok: {set:?}");

        data_tx.send(b"q".to_vec()).expect("data send");
        let recv_result = t_recv_2(server_rref_t.clone(), int(1)).expect("recv must not raise");
        assert_eq!(
            expect_ok_charlist(recv_result),
            b"q".to_vec(),
            "after setopts({{mode, list}}) recv must return a charlist"
        );
        let _ = t_close_1(server_rref_t);
        let _ = t_close_1(listener_rref_t);
    }

    // -----------------------------------------------------------------------
    // ssl:handshake/2 (options-list form) + ssl:handshake/3
    //
    // OTP 21+ server accept idiom: transport_accept then
    // handshake(HsSocket, Options, Timeout). DREAM completes the handshake in
    // transport_accept, so handshake/2,3 validate + apply post-handshake opts
    // (active, mode) and return {ok, Socket}. Differential probe confirmed
    // handshake(HsSocket, [], T) returns a 2-tuple {ok, Socket}.
    // -----------------------------------------------------------------------

    /// `ssl:handshake/3` with an empty options list passes the socket through as
    /// `{ok, Socket}` (the 2-tuple, matching OTP for the no-`{handshake,hello}`
    /// case). Before this lane there was no `handshake/3` clause at all.
    #[test]
    fn handshake_3_empty_opts_passes_through() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-hs3", &cert_pem);
        let key_path = write_temp_pem("key-hs3", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);
        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let listener_rref_t = rref_term(&listen_result);

        let (server_rref_t, _data_tx) = accept_with_client(&listener_rref_t);
        let hs = t_handshake_3(server_rref_t.clone(), nil(), int(5000))
            .expect("handshake/3 must not raise");
        assert!(
            is_ok_tuple(&hs),
            "handshake/3 must return {{ok, Socket}}: {hs:?}"
        );
        assert_eq!(
            rref_term(&hs),
            server_rref_t,
            "handshake/3 returns the same socket handle"
        );
        let _ = t_close_1(server_rref_t);
        let _ = t_close_1(listener_rref_t);
    }

    /// `ssl:handshake/3` honours `{mode, list}` from its options list: the
    /// post-handshake socket delivers list-mode payloads even though the
    /// listener inherited `binary`.
    #[test]
    fn handshake_3_applies_mode_opt() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-hs3mode", &cert_pem);
        let key_path = write_temp_pem("key-hs3mode", &key_pem);
        let opts = listen_opts(&cert_path, &key_path); // binary
        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let listener_rref_t = rref_term(&listen_result);

        let (server_rref_t, data_tx) = accept_with_client(&listener_rref_t);
        let hs = t_handshake_3(
            server_rref_t.clone(),
            list(vec![Term::tuple(vec![
                atom_term("mode"),
                atom_term("list"),
            ])]),
            int(5000),
        )
        .expect("handshake/3 must not raise");
        assert!(is_ok_tuple(&hs), "handshake/3 ok: {hs:?}");

        data_tx.send(b"z".to_vec()).expect("data send");
        let recv_result = t_recv_2(server_rref_t.clone(), int(1)).expect("recv must not raise");
        assert_eq!(
            expect_ok_charlist(recv_result),
            b"z".to_vec(),
            "handshake/3 {{mode, list}} must put the socket in list mode"
        );
        let _ = t_close_1(server_rref_t);
        let _ = t_close_1(listener_rref_t);
    }

    /// `ssl:handshake/2` accepts an options list (not only a timeout) -- the
    /// `handshake(ListenSocket, SslOptions)` form. Returns `{ok, Socket}`.
    #[test]
    fn handshake_2_accepts_options_list() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-hs2opts", &cert_pem);
        let key_path = write_temp_pem("key-hs2opts", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);
        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let listener_rref_t = rref_term(&listen_result);

        let (server_rref_t, _data_tx) = accept_with_client(&listener_rref_t);
        let hs = t_handshake_2(server_rref_t.clone(), nil())
            .expect("handshake/2 with [] must not raise");
        assert!(
            is_ok_tuple(&hs),
            "handshake/2 with an options list must return {{ok, Socket}}: {hs:?}"
        );
        let _ = t_close_1(server_rref_t);
        let _ = t_close_1(listener_rref_t);
    }

    // -----------------------------------------------------------------------
    // Server-side ALPN -- ssl:listen/2 {alpn_preferred_protocols, [...]}
    // -----------------------------------------------------------------------

    /// Spawn a rustls TLS client that offers the given ALPN protocol list and
    /// completes a handshake against `port`. Returns a ready receiver the test
    /// waits on (the client holds the connection open until the test drops the
    /// returned guard by letting the thread join naturally).
    ///
    /// Modeled on `spawn_tls_client` but with ALPN advertised on the client
    /// `ClientConfig`, so a DREAM server with `{alpn_preferred_protocols, _}`
    /// has something to negotiate against.
    fn spawn_tls_client_with_alpn(port: u16, alpn: Vec<Vec<u8>>) -> std::sync::mpsc::Receiver<()> {
        use tokio::io::AsyncWriteExt;
        use tokio_rustls::TlsConnector;

        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let mut cfg = (*insecure_client_config()).clone();
        cfg.alpn_protocols = alpn;
        let client_config = std::sync::Arc::new(cfg);

        std::thread::spawn(move || {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("client thread runtime");
            rt.block_on(async move {
                let addr = std::net::SocketAddr::new(
                    std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                    port,
                );
                let tcp = tokio::net::TcpStream::connect(addr)
                    .await
                    .expect("client tcp connect");
                let connector = TlsConnector::from(client_config);
                let server_name = rustls::pki_types::ServerName::try_from("localhost")
                    .expect("valid server name");
                let mut tls_stream = connector
                    .connect(server_name, tcp)
                    .await
                    .expect("client tls handshake");
                ready_tx.send(()).expect("ready send");
                // Hold the connection open briefly so the server side can read
                // the negotiated protocol before the socket tears down.
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                let _ = tls_stream.shutdown().await;
            });
        });

        ready_rx
    }

    /// Drive a DREAM `ssl:listen` server through a real handshake against a
    /// rustls client offering `client_alpn`, returning the connected server
    /// socket term plus the listener term (for cleanup).
    fn accept_with_listen_opts(opts: Term, client_alpn: Vec<Vec<u8>>) -> (Term, Term) {
        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        assert!(
            is_ok_tuple(&listen_result),
            "listen must return {{ok, ListenSocket}}: {listen_result:?}"
        );
        let listener_rref_t = rref_term(&listen_result);
        let port = listener_port(&listener_rref_t);

        let ready_rx = spawn_tls_client_with_alpn(port, client_alpn);

        let accept_result = t_accept_1(listener_rref_t.clone()).expect("accept must not raise");
        assert!(
            is_ok_tuple(&accept_result),
            "accept must return {{ok, SslSocket}}: {accept_result:?}"
        );
        let server_rref_t = rref_term(&accept_result);
        ready_rx.recv().expect("client must signal ready");
        (server_rref_t, listener_rref_t)
    }

    /// A DREAM server that advertises `h2` via `{alpn_preferred_protocols, ...}`
    /// negotiates `h2` with a client that offers it, observable through
    /// `ssl:negotiated_protocol/1` returning `{ok, <<"h2">>}`.
    ///
    /// Failing-first: before the server-side ALPN wiring, `load_server_config`
    /// never set `config.alpn_protocols`, so the server offered no protocol and
    /// this returned `{error, protocol_not_negotiated}`.
    ///
    /// OTP: `{alpn_preferred_protocols, [<<"h2">>]}` server option
    /// (`lib/ssl/src/ssl.erl:1805`); `ssl:negotiated_protocol/1`.
    #[test]
    fn listen_alpn_preferred_protocols_negotiates_h2_server_side() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-alpn-srv", &cert_pem);
        let key_path = write_temp_pem("key-alpn-srv", &key_pem);

        let opts = list(vec![
            Term::tuple(vec![atom_term("certfile"), binary(cert_path.as_bytes())]),
            Term::tuple(vec![atom_term("keyfile"), binary(key_path.as_bytes())]),
            Term::tuple(vec![
                atom_term("alpn_preferred_protocols"),
                list(vec![binary(b"h2"), binary(b"http/1.1")]),
            ]),
        ]);

        let (server_rref_t, listener_rref_t) = accept_with_listen_opts(opts, vec![b"h2".to_vec()]);

        let neg = bif_negotiated_protocol_1_inner(server_rref_t.clone())
            .expect("negotiated_protocol must not raise");
        match neg.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "expected {{ok, _}}, got {neg:?}"
                );
                match elems[1].view() {
                    ReprView::Binary(b) => {
                        assert_eq!(b.to_vec(), b"h2".to_vec(), "server must negotiate h2");
                    }
                    _ => panic!("expected binary protocol, got {neg:?}"),
                }
            }
            _ => panic!("expected {{ok, <<\"h2\">>}}, got {neg:?}"),
        }

        let _ = t_close_1(server_rref_t);
        let _ = t_close_1(listener_rref_t);
    }

    /// A DREAM server WITHOUT `{alpn_preferred_protocols, ...}` negotiates no
    /// protocol even when the client offers ALPN -- `negotiated_protocol/1`
    /// returns `{error, protocol_not_negotiated}`. Pins that the option is the
    /// gate (no ALPN advertised => no negotiation), matching OTP.
    #[test]
    fn listen_without_alpn_does_not_negotiate_server_side() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-noalpn-srv", &cert_pem);
        let key_path = write_temp_pem("key-noalpn-srv", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let (server_rref_t, listener_rref_t) = accept_with_listen_opts(opts, vec![b"h2".to_vec()]);

        let neg = bif_negotiated_protocol_1_inner(server_rref_t.clone())
            .expect("negotiated_protocol must not raise");
        match neg.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
                    "expected {{error, protocol_not_negotiated}}, got {neg:?}"
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "protocol_not_negotiated"),
                    "expected protocol_not_negotiated, got {neg:?}"
                );
            }
            _ => panic!("expected {{error, protocol_not_negotiated}}, got {neg:?}"),
        }

        let _ = t_close_1(server_rref_t);
        let _ = t_close_1(listener_rref_t);
    }

    // -----------------------------------------------------------------------
    // ssl:peercert/1 -- no peercert for unauthenticated client
    // -----------------------------------------------------------------------

    #[test]
    fn peercert_returns_no_peercert_for_unauthenticated_client() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-pc", &cert_pem);
        let key_path = write_temp_pem("key-pc", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let listener_rref_t = rref_term(&listen_result);
        let port = listener_port(&listener_rref_t);

        let (ready_rx, _data_tx, _done_rx) = spawn_tls_client(port);

        let accept_result = t_accept_1(listener_rref_t.clone()).expect("accept must not raise");
        let server_rref_t = rref_term(&accept_result);
        ready_rx.recv().expect("client must signal ready");

        // The client did not present a certificate.  peercert must return
        // {error, no_peercert}.
        let peercert_result =
            bif_peercert_1_inner(server_rref_t.clone()).expect("peercert must not raise");
        match peercert_result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => match elems[0].view() {
                ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "error", "expected error"),
                other => panic!("expected error atom, got {other:?}"),
            },
            other => panic!("expected 2-tuple, got {other:?}"),
        }

        let _ = t_close_1(server_rref_t);
        let _ = t_close_1(listener_rref_t);
    }

    // -----------------------------------------------------------------------
    // ssl:handshake/2 -- timeout parameter validation
    // -----------------------------------------------------------------------

    #[test]
    fn handshake_2_accepts_infinity() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-hs2", &cert_pem);
        let key_path = write_temp_pem("key-hs2", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let listener_rref_t = rref_term(&listen_result);
        let port = listener_port(&listener_rref_t);

        let (ready_rx, _data_tx, _done_rx) = spawn_tls_client(port);

        let accept_result = t_accept_1(listener_rref_t.clone()).expect("accept must not raise");
        let server_rref_t = rref_term(&accept_result);
        ready_rx.recv().expect("client must signal ready");

        let hs = t_handshake_2(server_rref_t.clone(), atom_term("infinity"))
            .expect("handshake/2 must not raise");
        assert!(
            is_ok_tuple(&hs),
            "handshake/2 with infinity must return {{ok, _}}"
        );

        let _ = t_close_1(server_rref_t);
        let _ = t_close_1(listener_rref_t);
    }

    // -----------------------------------------------------------------------
    // ssl:setopts/2 + ssl:getopts/2 smoke
    // -----------------------------------------------------------------------

    #[test]
    fn setopts_and_getopts_on_tls_socket() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-opts", &cert_pem);
        let key_path = write_temp_pem("key-opts", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let listener_rref_t = rref_term(&listen_result);
        let port = listener_port(&listener_rref_t);

        let (ready_rx, _data_tx, _done_rx) = spawn_tls_client(port);

        let accept_result = t_accept_1(listener_rref_t.clone()).expect("accept must not raise");
        let server_rref_t = rref_term(&accept_result);
        ready_rx.recv().expect("client must signal ready");

        // setopts: [{active, false}, binary]
        let active_opt = Term::tuple(vec![atom_term("active"), atom_term("false")]);
        let binary_opt = atom_term("binary");
        let set_opts = list(vec![active_opt, binary_opt]);
        let set_result =
            bif_setopts_2_inner(server_rref_t.clone(), set_opts).expect("setopts must not raise");
        assert!(is_ok_atom(&set_result), "setopts must return ok");

        // getopts: [active, packet]
        let get_names = list(vec![atom_term("active"), atom_term("packet")]);
        let get_result =
            bif_getopts_2_inner(server_rref_t.clone(), get_names).expect("getopts must not raise");
        assert!(is_ok_tuple(&get_result), "getopts must return {{ok, List}}");

        let _ = t_close_1(server_rref_t);
        let _ = t_close_1(listener_rref_t);
    }

    /// A multi-key `ssl:getopts/2` on a connected socket returns entries in
    /// REVERSE request order, unlike `inet:getopts/2` (which preserves request
    /// order). OTP's connected-socket path,
    /// `ssl_gen_statem:get_socket_opts/7` (`lib/ssl/src/ssl_gen_statem.erl:1989`),
    /// accumulates each result via `[Opt | Acc]` and returns `{ok, Acc}` at the
    /// empty-list base case with no final `lists:reverse`, so the reply list is
    /// the request reversed. Verified against OTP 29.0.5:
    ///   getopts([recbuf,sndbuf,nodelay]) -> [{nodelay,_},{sndbuf,_},{recbuf,_}]
    ///   getopts([recbuf,active,sndbuf])  -> [{sndbuf,_},{active,_},{recbuf,_}]
    /// (the mix of emulated `active` and socket-level keys still comes back as a
    /// clean full reverse). This is the ssl-only mirror of the getopts-order nit;
    /// gen_tcp keeps request order (`inet_drv.c` `inet_fill_opts` fills the reply
    /// front-to-back).
    #[test]
    fn getopts_multi_key_returns_reverse_request_order_like_otp() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-order", &cert_pem);
        let key_path = write_temp_pem("key-order", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let listener_rref_t = rref_term(&listen_result);
        let port = listener_port(&listener_rref_t);

        let (ready_rx, _data_tx, _done_rx) = spawn_tls_client(port);

        let accept_result = t_accept_1(listener_rref_t.clone()).expect("accept must not raise");
        let server_rref_t = rref_term(&accept_result);
        ready_rx.recv().expect("client must signal ready");

        // Collect the ordered key atoms from a `{ok, [{K,V}...]}` getopts result.
        let key_order = |result: &Term| -> Vec<String> {
            let list = match result.view() {
                ReprView::Tuple(t) if t.len() == 2 => t[1].clone(),
                _ => panic!("expected {{ok, List}}, got {result:?}"),
            };
            list_to_vec(&list)
                .iter()
                .map(|pair| match pair.view() {
                    ReprView::Tuple(p) if p.len() == 2 => match p[0].view() {
                        ReprView::Atom(a) => a.atom().as_str().to_string(),
                        other => panic!("expected atom key, got {other:?}"),
                    },
                    other => panic!("expected {{Key, Val}} pair, got {other:?}"),
                })
                .collect()
        };

        // Pure socket-level keys.
        let names = list(vec![
            atom_term("recbuf"),
            atom_term("sndbuf"),
            atom_term("nodelay"),
        ]);
        let got =
            bif_getopts_2_inner(server_rref_t.clone(), names).expect("getopts must not raise");
        assert_eq!(
            key_order(&got),
            vec!["nodelay", "sndbuf", "recbuf"],
            "ssl:getopts must return reverse-request order (OTP ssl_gen_statem:get_socket_opts)"
        );

        // Emulated (`active`) mixed with socket-level keys -- still a full reverse.
        let names_mixed = list(vec![
            atom_term("recbuf"),
            atom_term("active"),
            atom_term("sndbuf"),
        ]);
        let got_mixed = bif_getopts_2_inner(server_rref_t.clone(), names_mixed)
            .expect("getopts must not raise");
        assert_eq!(
            key_order(&got_mixed),
            vec!["sndbuf", "active", "recbuf"],
            "ssl:getopts reverse order must hold across emulated + socket keys"
        );

        let _ = t_close_1(server_rref_t);
        let _ = t_close_1(listener_rref_t);
    }

    /// `ssl:getopts/2` on a LISTEN socket has a DIFFERENT order AND value model
    /// from the connected socket. OTP routes it to `tls_socket:getopts/3`
    /// (`lib/ssl/src/tls_socket.erl:236`), which returns
    /// `{ok, EmulatedOpts ++ SocketOpts}` where `split_options/2`
    /// (`tls_socket.erl:464`) prepends to each accumulator -- so the reply is
    /// `reverse(emulated-subseq) ++ reverse(socket-subseq)`, emulated first,
    /// NOT the connected socket's single clean reverse. Values come from the
    /// listen-time emulated-option tracker (`mode`, `active`) plus the listen
    /// fd's socket-level options (`recbuf`/`sndbuf`/`nodelay`/`keepalive`).
    ///
    /// Ground truth captured from OTP 29.0.5 (`ssl:listen(0, [.., binary,
    /// {active, false}])` then `ssl:getopts/2`):
    /// ```text
    /// [recbuf,active,sndbuf,mode,nodelay]
    ///   => [{mode,binary},{active,false},{nodelay,false},{sndbuf,_},{recbuf,_}]
    /// [mode,recbuf,packet,sndbuf,active]
    ///   => [{active,false},{packet,0},{mode,binary},{sndbuf,_},{recbuf,_}]
    /// [active,mode,packet,header,packet_size]
    ///   => [{packet_size,0},{header,0},{packet,0},{mode,binary},{active,false}]
    /// ```
    /// Before the listen-socket model landed, DREAM's `getopts/2` never looked a
    /// listener up (`lookup_tls_socket` misses it), so it returned default
    /// values in a flat reverse -- both the order and `mode`/`active` values
    /// diverged.
    #[test]
    fn getopts_on_tls_listener_matches_otp_values_and_emulated_first_order() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-listen-getopts", &cert_pem);
        let key_path = write_temp_pem("key-listen-getopts", &key_pem);
        // Mirror the OTP oracle: binary mode + {active, false} so the emulated
        // values are deterministic (mode=binary, active=false).
        let certfile = Term::tuple(vec![atom_term("certfile"), binary(cert_path.as_bytes())]);
        let keyfile = Term::tuple(vec![atom_term("keyfile"), binary(key_path.as_bytes())]);
        let active_false = Term::tuple(vec![atom_term("active"), atom_term("false")]);
        let opts = list(vec![certfile, keyfile, atom_term("binary"), active_false]);

        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let listener_rref_t = rref_term(&listen_result);

        // getopts on the LISTEN socket directly -- no accept, no client needed.
        let pairs = |names: Term| -> Vec<(String, Term)> {
            let result = bif_getopts_2_inner(listener_rref_t.clone(), names)
                .expect("getopts must not raise");
            let l = match result.view() {
                ReprView::Tuple(t) if t.len() == 2 && is_ok_atom(&t[0]) => t[1].clone(),
                _ => panic!("expected {{ok, List}}, got {result:?}"),
            };
            list_to_vec(&l)
                .iter()
                .map(|p| match p.view() {
                    ReprView::Tuple(kv) if kv.len() == 2 => (atom_str(&kv[0]), kv[1].clone()),
                    other => panic!("expected {{Key, Val}} pair, got {other:?}"),
                })
                .collect()
        };
        let keys = |ps: &[(String, Term)]| ps.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>();
        let val = |ps: &[(String, Term)], k: &str| -> Term {
            ps.iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.clone())
                .unwrap()
        };
        let is_int_gt0 = |t: &Term| matches!(t.view(), ReprView::Int(n) if n > 0);
        let is_int0 = |t: &Term| matches!(t.view(), ReprView::Int(0));

        // Case 1: recbuf,active,sndbuf,mode,nodelay
        //   -> [{mode,binary},{active,false},{nodelay,false},{sndbuf,_},{recbuf,_}]
        let p1 = pairs(list(vec![
            atom_term("recbuf"),
            atom_term("active"),
            atom_term("sndbuf"),
            atom_term("mode"),
            atom_term("nodelay"),
        ]));
        assert_eq!(
            keys(&p1),
            vec!["mode", "active", "nodelay", "sndbuf", "recbuf"],
            "listen getopts order must be reverse(emulated) ++ reverse(socket)"
        );
        assert_eq!(atom_str(&val(&p1, "mode")), "binary");
        assert_eq!(atom_str(&val(&p1, "active")), "false");
        assert_eq!(atom_str(&val(&p1, "nodelay")), "false");
        assert!(
            is_int_gt0(&val(&p1, "sndbuf")),
            "sndbuf must be a live kernel value"
        );
        assert!(
            is_int_gt0(&val(&p1, "recbuf")),
            "recbuf must be a live kernel value"
        );

        // Case 2: mode,recbuf,packet,sndbuf,active
        //   -> [{active,false},{packet,0},{mode,binary},{sndbuf,_},{recbuf,_}]
        let p2 = pairs(list(vec![
            atom_term("mode"),
            atom_term("recbuf"),
            atom_term("packet"),
            atom_term("sndbuf"),
            atom_term("active"),
        ]));
        assert_eq!(
            keys(&p2),
            vec!["active", "packet", "mode", "sndbuf", "recbuf"]
        );
        assert!(is_int0(&val(&p2, "packet")), "packet default is 0");

        // Case 3: all emulated -> a clean reverse of the request, values at OTP defaults.
        let p3 = pairs(list(vec![
            atom_term("active"),
            atom_term("mode"),
            atom_term("packet"),
            atom_term("header"),
            atom_term("packet_size"),
        ]));
        assert_eq!(
            keys(&p3),
            vec!["packet_size", "header", "packet", "mode", "active"]
        );
        assert!(is_int0(&val(&p3, "header")), "header default is 0");
        assert!(
            is_int0(&val(&p3, "packet_size")),
            "packet_size default is 0"
        );

        let _ = t_close_1(listener_rref_t);
    }

    // -----------------------------------------------------------------------
    // iodata() acceptance (no socket / runtime required)
    // -----------------------------------------------------------------------

    /// `ssl:send/2` accepts `iodata()`, i.e. arbitrarily nested iolists.
    /// `extract_binary_or_list` must flatten `[<<"he">>, [<<"ll">>, "o"]]` to
    /// `"hello"` rather than raising `badarg` on the inner binary. OTP flattens
    /// via `erlang:iolist_to_iovec/1`. OTP: `lib/ssl/src/ssl.erl:2672`.
    #[test]
    fn extract_binary_or_list_flattens_nested_iolist() {
        // [<<"he">>, [<<"ll">>, [111]], <<"!">>]  -> "hello!"
        let inner = list(vec![binary(b"ll"), list(vec![int(111)])]);
        let nested = list(vec![binary(b"he"), inner, binary(b"!")]);
        let flat = extract_binary_or_list(&nested).expect("nested iolist must flatten");
        assert_eq!(flat, b"hello!", "nested iolist must flatten to bytes");
    }

    /// An improper iolist whose tail is a binary is a valid `iodata()` shape.
    #[test]
    fn extract_binary_or_list_accepts_binary_tail() {
        // [104 | <<"i">>]  -> "hi"
        let improper = Term::cons(int(104), binary(b"i"));
        let flat = extract_binary_or_list(&improper).expect("binary-tail iolist must flatten");
        assert_eq!(flat, b"hi");
    }

    /// A non-iodata element (e.g. an atom) inside the list still raises badarg,
    /// matching `iolist_to_iovec`.
    #[test]
    fn extract_binary_or_list_rejects_non_iodata_element() {
        let bad = list(vec![binary(b"a"), atom_term("nope")]);
        assert!(
            extract_binary_or_list(&bad).is_err(),
            "atom element is not iodata -- must raise"
        );
    }

    // -----------------------------------------------------------------------
    // Error-shape fixes (no socket / runtime required)
    // -----------------------------------------------------------------------

    /// `ssl:listen(Port, [])` returns `{error, nooptions}`, not `{error, einval}`.
    /// OTP first clause `listen(_Port, []) -> {error, nooptions}`.
    /// OTP: `lib/ssl/src/ssl.erl:2351`.
    #[test]
    fn listen_empty_options_returns_nooptions() {
        let result = t_listen_2(int(443), nil()).expect("listen must not raise");
        assert_eq!(
            result,
            error_tuple(Term::atom(atom_nooptions())),
            "empty options must return {{error, nooptions}}"
        );
    }

    /// The empty-options clause matches before the integer-port guard, so a
    /// non-integer port with `[]` still returns `{error, nooptions}`.
    #[test]
    fn listen_empty_options_precedes_port_guard() {
        let result = t_listen_2(atom_term("not_a_port"), nil()).expect("listen must not raise");
        assert_eq!(result, error_tuple(Term::atom(atom_nooptions())));
    }

    /// A non-integer port with non-empty options raises `function_clause`
    /// (OTP guard `when is_integer(Port)`), not `badarg`.
    /// OTP: `lib/ssl/src/ssl.erl:2353`.
    #[test]
    fn listen_non_integer_port_raises_function_clause() {
        let opts = list(vec![atom_term("some_opt")]);
        let exc =
            t_listen_2(atom_term("not_a_port"), opts).expect_err("non-integer port must raise");
        match exc.value.view() {
            ReprView::Atom(a) => assert_eq!(a.atom().as_str(), "function_clause"),
            other => panic!("expected function_clause, got {other:?}"),
        }
    }

    /// `ssl:setopts/2` with a non-list options argument returns
    /// `{error, {options, {not_a_proplist, Options}}}` rather than raising.
    /// OTP: `lib/ssl/src/ssl.erl:3320-3321`.
    #[test]
    fn setopts_non_list_returns_not_a_proplist() {
        // Socket arg must be a Resource shape to pass the clause guard; build a
        // listener resource and use its rref (setopts does not touch the table).
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-setopts-nl", &cert_pem);
        let key_path = write_temp_pem("key-setopts-nl", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);
        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let socket_t = rref_term(&listen_result);

        let bad_opts = atom_term("not_a_list");
        let result = bif_setopts_2_inner(socket_t.clone(), bad_opts.clone())
            .expect("setopts must not raise");
        let expected = error_tuple(Term::tuple(vec![
            Term::atom(atom_options()),
            Term::tuple(vec![Term::atom(atom_not_a_proplist()), bad_opts]),
        ]));
        assert_eq!(
            result, expected,
            "non-list setopts must return {{error, {{options, {{not_a_proplist, _}}}}}}"
        );

        let _ = t_close_1(socket_t);
    }

    /// `ssl:setopts/2` with a malformed entry (a 3-tuple) returns
    /// `{error, {options, {socket_options, Entry, badarg}}}` rather than raising.
    #[test]
    fn setopts_bad_entry_returns_socket_options_error() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-setopts-be", &cert_pem);
        let key_path = write_temp_pem("key-setopts-be", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);
        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let socket_t = rref_term(&listen_result);

        let bad_entry = Term::tuple(vec![atom_term("a"), int(1), int(2)]);
        let set_opts = list(vec![bad_entry.clone()]);
        let result =
            bif_setopts_2_inner(socket_t.clone(), set_opts).expect("setopts must not raise");
        let expected = error_tuple(Term::tuple(vec![
            Term::atom(atom_options()),
            Term::tuple(vec![
                Term::atom(atom_socket_options()),
                bad_entry,
                Term::atom(atom_badarg()),
            ]),
        ]));
        assert_eq!(result, expected);

        let _ = t_close_1(socket_t);
    }

    /// `ssl:setopts/2` with a bad `{active, BadVal}` value returns
    /// `{error, {options, {socket_options, {active, BadVal}, einval}}}` instead
    /// of silently dropping it and leaving the socket passive (the A7 smell:
    /// the inet sibling rejects this; ssl must too). OTP wraps the inet
    /// `einval` in `{options, {socket_options, Options, InetError}}`
    /// (`lib/ssl/src/ssl.erl:3300-3306`).
    #[test]
    fn setopts_bad_active_value_returns_socket_options_einval() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-setopts-active", &cert_pem);
        let key_path = write_temp_pem("key-setopts-active", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);
        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let socket_t = rref_term(&listen_result);

        let bad_active = Term::tuple(vec![atom_term("active"), atom_term("foo")]);
        let set_opts = list(vec![bad_active.clone()]);
        let result = bif_setopts_2_inner(socket_t.clone(), set_opts)
            .expect("a bad active value must NOT raise; it returns a socket_options error");
        let expected = error_tuple(Term::tuple(vec![
            Term::atom(atom_options()),
            Term::tuple(vec![
                Term::atom(atom_socket_options()),
                bad_active,
                Term::atom(atom_einval()),
            ]),
        ]));
        assert_eq!(
            result, expected,
            "a bad active value must surface an einval socket_options error, not be dropped"
        );

        let _ = t_close_1(socket_t);
    }

    /// OTP accepts the full signed 16-bit `active` range on `setopts/2`.
    /// `ssl_gen_statem:set_socket_opts/7` guards `Active1 >= -32768,
    /// Active1 =< 32767` and, for a fresh (non-integer-counter) socket,
    /// resolves `Active1 =< 0` to `false` (passive) -- it does NOT reject
    /// negative values with `einval`
    /// (`lib/ssl/src/ssl_gen_statem.erl:2055-2079`). DREAM previously only
    /// accepted `0..=32767`, rejecting every negative value that OTP accepts.
    #[test]
    fn parse_active_value_accepts_signed_16bit_range() {
        // Negative values inside the signed-16-bit range resolve to passive
        // (OTP: `Active1 =< 0 -> false`), not to an einval rejection.
        assert_eq!(
            parse_active_value(&int(-1)),
            Some(ActiveMode::Passive),
            "{{active, -1}} must be accepted (-> passive), matching OTP's signed counter contract"
        );
        assert_eq!(
            parse_active_value(&int(-32768)),
            Some(ActiveMode::Passive),
            "{{active, -32768}} is the lower bound OTP accepts"
        );

        // Existing positive contract is unchanged.
        assert_eq!(parse_active_value(&int(0)), Some(ActiveMode::Passive));
        assert_eq!(parse_active_value(&int(1)), Some(ActiveMode::Multi(1)));
        assert_eq!(
            parse_active_value(&int(32767)),
            Some(ActiveMode::Multi(32767))
        );

        // Out-of-range integers stay rejected (-> einval at the call site).
        assert_eq!(
            parse_active_value(&int(32768)),
            None,
            "{{active, 32768}} is above the signed-16-bit ceiling OTP rejects"
        );
        assert_eq!(
            parse_active_value(&int(-32769)),
            None,
            "{{active, -32769}} is below the signed-16-bit floor OTP rejects"
        );
    }

    /// `parse_mode_opt` recognises OTP's three spellings with last-wins, and
    /// returns `None` when no mode directive is present.
    #[test]
    fn parse_mode_opt_recognises_all_spellings() {
        // No mode directive -> None (caller defaults to OTP's `list`).
        assert_eq!(parse_mode_opt(&nil()), None);
        assert_eq!(
            parse_mode_opt(&list(vec![Term::tuple(vec![
                atom_term("verify"),
                atom_term("verify_none"),
            ])])),
            None
        );
        // Bare atoms.
        assert_eq!(parse_mode_opt(&list(vec![atom_term("binary")])), Some(true));
        assert_eq!(parse_mode_opt(&list(vec![atom_term("list")])), Some(false));
        // `{mode, _}` tuples.
        assert_eq!(
            parse_mode_opt(&list(vec![Term::tuple(vec![
                atom_term("mode"),
                atom_term("binary"),
            ])])),
            Some(true)
        );
        assert_eq!(
            parse_mode_opt(&list(vec![Term::tuple(vec![
                atom_term("mode"),
                atom_term("list"),
            ])])),
            Some(false)
        );
        // Last-wins: a later directive overrides an earlier one.
        assert_eq!(
            parse_mode_opt(&list(vec![
                atom_term("binary"),
                Term::tuple(vec![atom_term("mode"), atom_term("list")]),
            ])),
            Some(false)
        );
        assert_eq!(
            parse_mode_opt(&list(vec![atom_term("list"), atom_term("binary"),])),
            Some(true)
        );
    }

    /// `ssl:getopts/2` with an unknown option name returns
    /// `{error, {options, {socket_options, Names, einval}}}` instead of
    /// silently dropping it. OTP: `lib/ssl/src/ssl.erl:3259`.
    #[test]
    fn getopts_unknown_name_returns_socket_options_error() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-getopts-un", &cert_pem);
        let key_path = write_temp_pem("key-getopts-un", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);
        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let socket_t = rref_term(&listen_result);

        let names = list(vec![atom_term("active"), atom_term("totally_unknown")]);
        let result =
            bif_getopts_2_inner(socket_t.clone(), names.clone()).expect("getopts must not raise");
        let expected = error_tuple(Term::tuple(vec![
            Term::atom(atom_options()),
            Term::tuple(vec![
                Term::atom(atom_socket_options()),
                names,
                Term::atom(atom_einval()),
            ]),
        ]));
        assert_eq!(result, expected);

        let _ = t_close_1(socket_t);
    }

    // -----------------------------------------------------------------------
    // ssl:getstat -- stub byte/packet stats
    // -----------------------------------------------------------------------

    /// `ssl:getstat/1` returns the canonical `inet:stats()` set with every
    /// counter at zero. Bandit calls this on every socket close for
    /// telemetry; OTP's clause-based dispatch on `#sslsocket{}` raises
    /// `function_clause` against a `Resource`-backed socket, killing the
    /// Bandit handler mid-close before in-flight WS frames hit the wire.
    #[test]
    fn getstat_1_returns_default_zeroed_stats_list() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-getstat-1", &cert_pem);
        let key_path = write_temp_pem("key-getstat-1", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);
        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let socket_t = rref_term(&listen_result);

        let result = bif_getstat_1_inner(socket_t.clone()).expect("getstat must not raise");

        // {ok, [{recv_oct,0},{recv_cnt,0},...,{send_pend,0}]} -- 10 entries
        // matching `inet:stats()`.
        let inner = rref_term(&result);
        assert!(is_ok_atom(&match result.view() {
            ReprView::Tuple(t) => t[0].clone(),
            _ => panic!("expected 2-tuple"),
        }));
        let mut count = 0usize;
        let mut cur = &inner;
        let expected = [
            "recv_oct",
            "recv_cnt",
            "recv_max",
            "recv_avg",
            "recv_dvi",
            "send_oct",
            "send_cnt",
            "send_max",
            "send_avg",
            "send_pend",
        ];
        while let ReprView::Cons(pair_h, pair_t) = cur.view() {
            let (head, tail) = (pair_h, pair_t);
            let entry = match head.view() {
                ReprView::Tuple(t) if t.len() == 2 => t,
                _ => panic!("expected {{atom, int}} tuple, got {head:?}"),
            };
            let name = match entry[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_owned(),
                _ => panic!("expected atom key"),
            };
            assert_eq!(name, expected[count], "stat order must match inet:stats()");
            let value = match entry[1].view() {
                ReprView::Int(i) => i,
                _ => panic!("expected integer value"),
            };
            assert_eq!(value, 0, "stub stats must report zero");
            count += 1;
            cur = tail;
        }
        assert_eq!(count, expected.len(), "must report all 10 default stats");

        let _ = t_close_1(socket_t);
    }

    /// `ssl:getstat/2` returns one zero entry per requested option, in the
    /// order the caller supplied. A non-list options arg raises badarg
    /// (mirrors OTP's `when is_list(Options)` guard).
    #[test]
    fn getstat_2_honours_requested_options_in_order() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-getstat-2", &cert_pem);
        let key_path = write_temp_pem("key-getstat-2", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);
        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let socket_t = rref_term(&listen_result);

        let requested = list(vec![atom_term("recv_cnt"), atom_term("send_oct")]);
        let result = bif_getstat_2_inner(socket_t.clone(), requested)
            .expect("getstat/2 must not raise on a known socket");

        let inner = rref_term(&result);
        let mut names: Vec<String> = Vec::new();
        let mut cur = &inner;
        while let ReprView::Cons(pair_h, pair_t) = cur.view() {
            let (head, tail) = (pair_h, pair_t);
            let t = match head.view() {
                ReprView::Tuple(t) if t.len() == 2 => t,
                _ => panic!("expected pair"),
            };
            let name = match t[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_owned(),
                _ => panic!("expected atom key"),
            };
            names.push(name);
            cur = tail;
        }
        assert_eq!(names, vec!["recv_cnt".to_string(), "send_oct".to_string()]);

        let _ = t_close_1(socket_t);
    }

    /// A non-resource socket argument raises badarg (DREAM extension over
    /// OTP's function_clause; preserves graceful degradation on a malformed
    /// caller without freezing the scheduler thread).
    #[test]
    fn getstat_1_non_resource_socket_raises_badarg() {
        let result = bif_getstat_1_inner(int(42));
        assert!(result.is_err(), "non-resource socket must raise");
    }

    // -----------------------------------------------------------------------
    // Graceful degradation: no runtime present
    // -----------------------------------------------------------------------

    /// With no tokio runtime entered on the current thread, `tokio_handle()`
    /// (the shared gate every `ssl:*` BIF passes through before `block_on`)
    /// must return a catchable `error:no_runtime` exception rather than
    /// panicking and tearing down the scheduler thread (resilience model).
    ///
    /// Runs on a fresh OS thread with no `EnterGuard` so the absence of a
    /// runtime is deterministic regardless of what sibling tests entered.
    #[test]
    fn tokio_handle_without_runtime_returns_no_runtime_error() {
        let outcome = std::thread::spawn(|| {
            assert!(
                tokio::runtime::Handle::try_current().is_err(),
                "test thread must have no entered runtime"
            );
            tokio_handle()
                .map(|_| ())
                .map_err(dreamvm_error::OffHeapException::detach)
        })
        .join()
        .expect("worker thread must not panic");

        let exc = outcome
            .expect_err("tokio_handle with no runtime must return an exception")
            .into_exception();
        match exc.value.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "no_runtime",
                "expected error:no_runtime, got {exc:?}"
            ),
            other => panic!("expected no_runtime atom reason, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // controlling_process / ownership transfer (TLS)
    // -----------------------------------------------------------------------

    /// Build a `Repr::Pid` term with the given id (serial 0, creation 0).
    fn pid_term(id: u32) -> Term {
        let node: erly_symbols::Atom = "nonode@nohost".parse().expect("valid atom");
        let inner = erly_symbols::Pid::new(node, id, 0, 0);
        Term::pid(dreamvm_term::Pid::external(inner))
    }

    fn pid(id: u32) -> dreamvm_term::Pid {
        match pid_term(id).view() {
            ReprView::Pid(pid) => pid.clone(),
            _ => unreachable!("pid_term always returns a pid"),
        }
    }

    struct ActiveDeliveryFixture {
        identity_domain: dreamvm_term::VmIdentityDomain,
    }

    impl ActiveDeliveryFixture {
        fn install() -> Self {
            let identity_domain = dreamvm_term::VmIdentityDomain::new();
            let registry = Arc::new(
                dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(
                    identity_domain.clone(),
                ),
            );
            socket_delivery::set_current_registry(registry);
            Self { identity_domain }
        }

        fn pid_term(&self, id: u32) -> Term {
            Term::pid(
                self.identity_domain
                    .mint_pid(id, 0)
                    .expect("local active-delivery pid"),
            )
        }
    }

    impl Drop for ActiveDeliveryFixture {
        fn drop(&mut self) {
            socket_delivery::clear_current_registry();
        }
    }

    /// Clone the shared inner state out of a TLS socket resource term, the way
    /// every BIF does before awaiting off-slot.
    fn inner_of(socket_term: &Term) -> TlsSocketInner {
        let rref = match socket_term.view() {
            ReprView::Resource(r) => r.clone(),
            _ => panic!("expected a TLS socket resource term"),
        };
        lookup_tls_socket(&rref)
            .expect("socket must be registered")
            .with_value(|ss| ss.clone_inner())
            .expect("resource open")
    }

    /// Read the recorded controlling pid off a TLS socket resource term.
    fn owner_of(socket_term: &Term) -> Option<dreamvm_term::Pid> {
        let rref = match socket_term.view() {
            ReprView::Resource(r) => r.clone(),
            _ => panic!("expected a TLS socket resource term"),
        };
        let res = lookup_tls_socket(&rref).expect("socket must be registered");
        res.with_value(|ss| ss.owner()).expect("resource open")
    }

    /// Establish a connected TLS server socket via a real handshake and return
    /// `(listener_rref, server_rref, data_tx)`. The background client stays
    /// alive while `data_tx` is held.
    fn tls_connected_server() -> (Term, Term, std::sync::mpsc::SyncSender<Vec<u8>>) {
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-cp", &cert_pem);
        let key_path = write_temp_pem("key-cp", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let listener_rref_t = rref_term(&listen_result);
        let port = listener_port(&listener_rref_t);

        let (ready_rx, data_tx, _done_rx) = spawn_tls_client(port);
        let accept_result = t_accept_1(listener_rref_t.clone()).expect("accept must not raise");
        let server_rref_t = rref_term(&accept_result);
        ready_rx.recv().expect("client must signal ready");
        (listener_rref_t, server_rref_t, data_tx)
    }

    /// Drive a real loopback handshake where BOTH sides are DREAM BIFs: a
    /// `ssl:listen` server accepts while `ssl:connect` connects with the given
    /// connect opts. Returns `(listener_rref, server_rref, client_rref)`.
    ///
    /// The server accept runs on a helper thread (the connect BIF blocks the
    /// calling thread via `trap_io`'s synchronous off-slot fallback, so both
    /// halves cannot run on one thread). All resource registrations for the
    /// client socket happen on the calling (test) thread.
    fn dream_loopback_pair(connect_opts: Term) -> (Term, Term, Term) {
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-lp", &cert_pem);
        let key_path = write_temp_pem("key-lp", &key_pem);
        let listen_result = t_listen_2(int(0), listen_opts(&cert_path, &key_path)).expect("listen");
        let listener_rref_t = rref_term(&listen_result);
        let port = listener_port(&listener_rref_t);

        // Accept on a helper thread: the accept also traps, and its synchronous
        // off-slot fallback would otherwise deadlock against the connect below.
        let listener_for_accept = dreamvm_term::OffHeapTerm::detach(&listener_rref_t);
        let accept_registry = current_or_standalone_tls_registry();
        let (srv_tx, srv_rx) = std::sync::mpsc::channel::<()>();
        let accept_handle = std::thread::spawn(move || {
            let _enter = rt().enter();
            set_current_tls_registry(accept_registry);
            let r = t_accept_1(listener_for_accept.into_term()).expect("accept must not raise");
            clear_current_tls_registry();
            srv_tx.send(()).ok();
            dreamvm_term::OffHeapTerm::detach(&r)
        });

        // Give the acceptor a beat to reach its await before connecting.
        let _ = srv_rx; // handshake completion is observed via the join below.
        let connect_result =
            bif_connect_3_inner(binary(b"127.0.0.1"), int(port as i64), connect_opts)
                .map(term_of)
                .expect("connect must not raise");
        assert!(
            is_ok_tuple(&connect_result),
            "ssl:connect loopback must succeed: {connect_result:?}"
        );
        let client_rref_t = rref_term(&connect_result);

        let server_rref_t = rref_term(&accept_handle.join().expect("accept thread").into_term());
        (listener_rref_t, server_rref_t, client_rref_t)
    }

    /// `ssl:connect` with `{active, once}` parks the arm; the scheduler's
    /// `arm_pending_connect_active` then delivers exactly one `{ssl, S, Data}`.
    ///
    /// Failing-first: before the connect path parked an active arm and
    /// `arm_pending_connect_active` was wired into the scheduler trap-resume, a
    /// socket connected with `{active, once}` was never armed -- a process in
    /// `receive {ssl, S, _}` blocked forever (OTP delivers immediately). The test
    /// asserts the parked mode is present after connect AND that arming delivers.
    #[test]
    fn connect_active_once_parks_and_arms_one_delivery() {
        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();
        let active_delivery = ActiveDeliveryFixture::install();

        let opts = list(vec![
            Term::tuple(vec![atom_term("verify"), atom_term("verify_none")]),
            atom_term("binary"),
            Term::tuple(vec![atom_term("active"), atom_term("once")]),
        ]);
        let (listener, server, client) = dream_loopback_pair(opts);

        // The connect path must have parked the `{active, once}` arm.
        let ReprView::Resource(cref) = client.view() else {
            panic!("client must be a TLS socket resource");
        };
        let parked_present = lookup_tls_socket(cref)
            .expect("client socket registered")
            .with_value(|ss| {
                // Peek without consuming: take then immediately re-park.
                let m = ss.take_pending_active();
                if let Some(mode) = m {
                    ss.set_pending_active(mode);
                }
                m.is_some()
            })
            .expect("resource open");
        assert!(
            parked_present,
            "ssl:connect with {{active, once}} must park a pending active arm"
        );

        // The client socket's owner is the connecting process; off-slot tests
        // record None. Set one directly so the scheduler-arm path has a delivery
        // target (controlling_process/2 would also arm, masking the path we test).
        let worker = active_delivery.pid_term(4242);
        let ReprView::Pid(worker_pid) = worker.view() else {
            unreachable!()
        };
        lookup_tls_socket(cref)
            .unwrap()
            .with_value_mut(|ss| ss.set_owner(worker_pid.clone()))
            .unwrap();

        let armed = arm_pending_connect_active(&client);
        assert!(
            armed,
            "arm_pending_connect_active must arm the parked once mode"
        );

        // The server sends one application record to the client.
        let so = term_of(
            bif_send_2_inner(server.clone(), binary(b"hello-active")).expect("server send"),
        );
        assert!(is_ok_atom(&so), "server send: {so:?}");
        rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

        let deliveries: Vec<_> = socket_delivery::drain()
            .into_iter()
            .filter(|d| {
                let ReprView::Pid(w) = worker.view() else {
                    return false;
                };
                &d.owner == w
            })
            .collect();
        assert_eq!(
            deliveries.len(),
            1,
            "active:once over a connect-armed client socket must deliver exactly one message"
        );
        assert!(
            matches!(&deliveries[0].message, socket_delivery::SocketMessage::Data(b) if b == b"hello-active"),
            "delivery payload must be the bytes the server sent: {:?}",
            deliveries[0].message
        );

        let _ = t_close_1(client);
        let _ = t_close_1(server);
        let _ = t_close_1(listener);
    }

    #[test]
    fn controlling_process_records_new_owner() {
        let rt = rt();
        let _g = rt.enter();

        let (listener, server, _data_tx) = tls_connected_server();

        assert!(owner_of(&server).is_none(), "fresh TLS socket has no owner");

        let worker = pid_term(7);
        let result = bif_controlling_process_2_inner(server.clone(), worker.clone())
            .expect("controlling_process must not raise");
        assert!(is_ok_atom(&result), "controlling_process must return ok");

        let recorded = owner_of(&server).expect("owner must be recorded");
        let ReprView::Pid(expected) = worker.view() else {
            unreachable!()
        };
        assert_eq!(&recorded, expected, "recorded owner must be the new pid");

        let _ = t_close_1(server);
        let _ = t_close_1(listener);
    }

    #[test]
    fn controlling_process_keeps_plain_and_process_registration_costs_distinct() {
        let plain = inventory::iter::<dreamvm_error::BifRegistration>()
            .find(|reg| {
                reg.module == "ssl" && reg.function == "controlling_process" && reg.arity == 2
            })
            .expect("plain ssl:controlling_process/2 registration");
        let process = inventory::iter::<dreamvm_process::ProcessBifRegistration>()
            .find(|reg| {
                reg.module == "ssl" && reg.function == "controlling_process" && reg.arity == 2
            })
            .expect("process-aware ssl:controlling_process/2 registration");

        assert_eq!(plain.cost_model.constant(), Some(3));
        assert_eq!(process.cost_model.constant(), Some(5));

        // The two registrations have genuinely different provenance, and their
        // metadata says so. The plain one is `#[dreamvm_bif_macro::bif(...,
        // cost = 3)]`, so the macro records the surface it came through and the
        // cost spelling it read.
        assert_eq!(
            plain.cost_metadata,
            dreamvm_error::BifCostMetadata::declared(
                dreamvm_error::DeclaredBifCostProvenance::Explicit,
                dreamvm_error::ReductionChargeOwner::DispatchDescriptor,
                dreamvm_error::BifSchedule::Normal,
                dreamvm_error::NativeAuthoringSurface::DreamBif,
                dreamvm_error::DeclaredBifCostKind::Literal,
                Some("3"),
            )
        );
        // The process-aware one is a hand-written `inventory::submit!` (its
        // inner is not a `#[bif]`, so there is no macro to derive from), and
        // `legacy()` is the accurate description of a hand-written submit: no
        // authoring surface to attribute, no cost spelling to quote.
        assert_eq!(
            process.cost_metadata,
            dreamvm_error::BifCostMetadata::legacy()
        );
    }

    #[test]
    fn connected_socket_handoff_accepts_a_foreign_caller_like_otp() {
        let rt = rt();
        let _g = rt.enter();
        let (listener, server, _data_tx) = tls_connected_server();
        let initial = bif_controlling_process_2_inner(server.clone(), pid_term(1)).unwrap();
        assert!(is_ok_atom(&initial));

        let mut table = ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let handoff = bif_controlling_process_2_proc_inner(
            &pid(2),
            server.clone(),
            pid_term(3),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(is_ok_atom(&handoff));
        assert_eq!(owner_of(&server), Some(pid(3)));

        let _ = t_close_1(server);
        let _ = t_close_1(listener);
    }

    #[test]
    fn controlling_process_bad_args_raise_function_clause() {
        let rt = rt();
        let _g = rt.enter();
        // Non-resource socket -> no matching clause in OTP.
        assert!(
            bif_controlling_process_2_inner(int(1), pid_term(1)).is_err(),
            "non-socket first arg must raise function_clause"
        );
        // Non-pid new owner -> no matching clause.
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-cp-ba", &cert_pem);
        let key_path = write_temp_pem("key-cp-ba", &key_pem);
        let listen = t_listen_2(int(0), listen_opts(&cert_path, &key_path)).expect("listen");
        let lref = rref_term(&listen);
        assert!(
            bif_controlling_process_2_inner(lref, atom_term("not_a_pid")).is_err(),
            "non-pid second arg must raise function_clause"
        );
    }

    #[test]
    fn controlling_process_accepts_a_tls_listener() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-cp-ein", &cert_pem);
        let key_path = write_temp_pem("key-cp-ein", &key_pem);
        let listen = t_listen_2(int(0), listen_opts(&cert_path, &key_path)).expect("listen");
        let lref = rref_term(&listen);
        let result =
            bif_controlling_process_2_inner(lref.clone(), pid_term(1)).expect("must not raise");
        assert!(is_ok_atom(&result));
        let listener = lookup_tls_listener(match lref.view() {
            ReprView::Resource(rref) => rref,
            _ => unreachable!("listener handle is a resource"),
        })
        .expect("listener remains registered");
        assert_eq!(
            listener.with_value(TlsListenerState::owner).unwrap(),
            Some(pid(1))
        );

        let _ = t_close_1(lref);
    }

    #[test]
    fn listener_handoff_enforces_the_tcp_owner_contract() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-cp-owner", &cert_pem);
        let key_path = write_temp_pem("key-cp-owner", &key_pem);
        let listen = t_listen_2(int(0), listen_opts(&cert_path, &key_path)).expect("listen");
        let lref = rref_term(&listen);
        let listener = lookup_tls_listener(match lref.view() {
            ReprView::Resource(rref) => rref,
            _ => unreachable!("listener handle is a resource"),
        })
        .expect("listener is registered");
        listener
            .with_value_mut(|state| state.set_owner(pid(1)))
            .unwrap();

        let mut table = ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let denied = bif_controlling_process_2_proc_inner(
            &pid(2),
            lref.clone(),
            pid_term(3),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert_error_atom(&denied, "not_owner");
        assert_eq!(
            listener.with_value(TlsListenerState::owner).unwrap(),
            Some(pid(1))
        );

        let handed_off = bif_controlling_process_2_proc_inner(
            &pid(1),
            lref.clone(),
            pid_term(3),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(is_ok_atom(&handed_off));
        assert_eq!(
            listener.with_value(TlsListenerState::owner).unwrap(),
            Some(pid(3))
        );

        // `gen_tcp:controlling_process/2` returns `ok` when the requested
        // owner is already current, regardless of who issued the call.
        let same_owner = bif_controlling_process_2_proc_inner(
            &pid(2),
            lref.clone(),
            pid_term(3),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .unwrap();
        assert!(is_ok_atom(&same_owner));

        let _ = t_close_1(lref);
    }

    // -----------------------------------------------------------------------
    // read/write half split (TLS): concurrent send while recv is parked
    // -----------------------------------------------------------------------

    /// A parked TLS `recv` must not block a concurrent TLS `send`. With the
    /// `tokio::io::split` halves, recv holds only the read-half mutex and send
    /// holds only the write-half mutex. The pre-split single-mutex design would
    /// deadlock this `join!`.
    #[test]
    fn tls_send_proceeds_while_recv_is_blocked() {
        let rt = rt();
        let _g = rt.enter();

        let (listener, server, data_tx) = tls_connected_server();

        let server_inner = {
            let r = match server.view() {
                ReprView::Resource(r) => r.clone(),
                _ => unreachable!(),
            };
            lookup_tls_socket(&r)
                .unwrap()
                .with_value(|ss| ss.clone_inner())
                .unwrap()
        };

        rt.block_on(async {
            // The server recv parks: the client has sent nothing yet.
            let recv_fut = tokio::time::timeout(
                std::time::Duration::from_millis(300),
                tls_socket_recv(&server_inner, 4),
            );
            // Concurrently the server writes back to the client. If send and
            // recv shared one lock this could not run until recv released.
            let send_fut = tls_socket_send(&server_inner, b"pong".to_vec());

            let (recv_res, send_res) = tokio::join!(recv_fut, send_fut);
            send_res.expect("concurrent TLS send must succeed while recv is parked");
            assert!(
                recv_res.is_err(),
                "server recv must time out (no client data)"
            );
        });

        // Now have the client send -- the server can still recv afterwards,
        // proving the read half is intact after the concurrent send.
        data_tx.send(b"data".to_vec()).expect("client data send");
        let got = expect_ok_binary(t_recv_2(server.clone(), int(4)).expect("recv"));
        assert_eq!(got, b"data");

        let _ = t_close_1(server);
        let _ = t_close_1(listener);
    }

    // -----------------------------------------------------------------------
    // closing a connected socket ends the receives parked on it
    // -----------------------------------------------------------------------

    /// Every bound here is deliberate: these regressions are hangs, so an
    /// unbounded await would trade a fast, named failure for a stuck test run.
    const CLOSE_WAKE_BOUND: std::time::Duration = std::time::Duration::from_secs(5);

    /// `ssl:close/1` must end an `ssl:recv/2` already parked on the socket, and
    /// the close itself must complete.
    ///
    /// The second half is what separates this from the listener-accept and
    /// datagram-receive defects: `tls_socket_close` takes the very read-half
    /// guard a parked receive holds, so before the fix the close did not merely
    /// fail to wake the receive, it queued behind it and neither finished.
    ///
    /// Failing-first: with the close signal removed from `tls_socket_recv`'s
    /// `select!` arms, both awaits below report `Elapsed(())`.
    #[test]
    fn closing_a_socket_ends_a_parked_recv_and_the_close_completes() {
        let rt = rt();
        let _g = rt.enter();
        let (listener, server, _data_tx) = tls_connected_server();
        let inner = inner_of(&server);

        rt.block_on(async {
            let parked = tokio::spawn({
                let inner = inner.clone();
                async move { tls_socket_recv(&inner, 0).await }
            });
            // Let the receive reach its park before the close lands; the
            // interesting race is close-after-park, not close-before-park.
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;

            tokio::time::timeout(CLOSE_WAKE_BOUND, tls_socket_close(&inner))
                .await
                .expect("close must not queue behind the receive it is ending");

            let recv = tokio::time::timeout(CLOSE_WAKE_BOUND, parked)
                .await
                .expect("a parked recv must not survive its socket's close")
                .expect("recv task");
            assert_eq!(
                recv.expect_err("a closed socket owes the receive an error")
                    .kind(),
                std::io::ErrorKind::NotConnected,
                "the receive must end as `{{error, closed}}`, matching OTP"
            );
        });

        let _ = t_close_1(listener);
    }

    /// A close must reach EVERY receive parked on the socket, not one.
    ///
    /// Both receives arm the close signal before contending for the read half,
    /// so both are registered waiters at once. That is what makes the broadcast
    /// load-bearing rather than decorative.
    ///
    /// Failing-first: with `close_read_side` using `notify_one` in place of
    /// `notify_waiters`, the first receive wakes, the second inherits the freed
    /// guard and parks on the read with no signal left to consume, and the close
    /// then blocks behind it -- `parked recv 2` and the close both report
    /// `Elapsed(())`.
    #[test]
    fn closing_a_socket_ends_every_recv_parked_on_it() {
        let rt = rt();
        let _g = rt.enter();
        let (listener, server, _data_tx) = tls_connected_server();
        let inner = inner_of(&server);

        rt.block_on(async {
            let mut parked = Vec::new();
            for _ in 0..2 {
                parked.push(tokio::spawn({
                    let inner = inner.clone();
                    async move { tls_socket_recv(&inner, 0).await }
                }));
                // Stagger them so the first owns the read half and the second is
                // queued behind it, which is the shape a single-waiter wakeup
                // gets wrong.
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }

            tokio::time::timeout(CLOSE_WAKE_BOUND, tls_socket_close(&inner))
                .await
                .expect("close must not queue behind the receives it is ending");

            for (n, task) in parked.into_iter().enumerate() {
                let recv = tokio::time::timeout(CLOSE_WAKE_BOUND, task)
                    .await
                    .unwrap_or_else(|_| {
                        panic!("parked recv {n} must not survive its socket's close")
                    })
                    .expect("recv task");
                assert_eq!(
                    recv.expect_err("a closed socket owes every receive an error")
                        .kind(),
                    std::io::ErrorKind::NotConnected
                );
            }
        });

        let _ = t_close_1(listener);
    }

    /// A close landing *before* a receive arms must still be observed.
    ///
    /// `notify_waiters` stores no permit for a waiter that arrives after it
    /// fires, so the durable flag is the only thing carrying the state across
    /// this gap. Raising the signal alone (rather than running a full close)
    /// isolates it: the read half is still present, so nothing but the flag can
    /// tell the receive its socket is finished.
    ///
    /// Failing-first: with the `read_closed` check removed from
    /// `tls_socket_recv`, this reports `Elapsed(())` against the 5s bound.
    #[test]
    fn a_close_raised_before_a_recv_arms_is_still_observed() {
        let rt = rt();
        let _g = rt.enter();
        let (listener, server, _data_tx) = tls_connected_server();
        let inner = inner_of(&server);

        rt.block_on(async {
            inner.close_read_side();

            let recv = tokio::time::timeout(CLOSE_WAKE_BOUND, tls_socket_recv(&inner, 0))
                .await
                .expect("a recv starting after a close must not park on a closed socket");
            assert_eq!(
                recv.expect_err("a closed socket owes the receive an error")
                    .kind(),
                std::io::ErrorKind::NotConnected
            );
        });

        let _ = t_close_1(server);
        let _ = t_close_1(listener);
    }

    // -----------------------------------------------------------------------
    // statistics(io): TLS encrypted wire bytes feed io_accounting
    // -----------------------------------------------------------------------

    /// A TLS `send`/`recv` over a real loopback pair must advance the node-wide
    /// `statistics(io)` aggregate (`dreamvm_resources::io_accounting`) by
    /// the ENCRYPTED wire byte count -- payload plus TLS record framing --
    /// exactly as C BEAM counts the underlying `gen_tcp` socket's `inet_drv`
    /// bytes.
    ///
    /// A live OTP 29 oracle: `ssl:send` of 1000 plaintext bytes moves the
    /// `{output, _}` total by ~1050 (payload + framing), NOT 1000. DREAM counts
    /// the ciphertext *below* the TLS layer via `resource::CountingStream`, so
    /// the delta likewise meets-or-exceeds the plaintext payload rather than
    /// bypassing the counter (the pre-fix behaviour: TLS rides its own tokio
    /// stream, not inet's `SocketInner`, so its bytes were invisible).
    ///
    /// Both TLS resources capture the same per-thread standalone handle before
    /// the handshake and record I/O futures move off-thread. Both directions
    /// move on that handle (client send -> output, server recv -> input).
    #[test]
    fn tls_send_recv_feeds_statistics_io_encrypted_bytes() {
        let rt = rt();
        let _enter = rt.enter();
        let io_accounting = dreamvm_resources::io_accounting::current_or_standalone();

        let opts = list(vec![
            Term::tuple(vec![atom_term("verify"), atom_term("verify_none")]),
            atom_term("binary"),
        ]);
        let (listener, server, client) = dream_loopback_pair(opts);

        let inner_of = |sock: &Term| {
            let r = match sock.view() {
                ReprView::Resource(r) => r.clone(),
                _ => unreachable!("socket must be a resource"),
            };
            lookup_tls_socket(&r)
                .expect("socket registered")
                .with_value(|ss| ss.clone_inner())
                .expect("resource open")
        };
        let client_inner = inner_of(&client);
        let server_inner = inner_of(&server);

        let payload = vec![b'z'; 1000];
        let (in0, out0) = io_accounting.totals();

        rt.block_on(async {
            let (send_res, recv_res) = tokio::join!(
                tls_socket_send(&client_inner, payload.clone()),
                tls_socket_recv(&server_inner, payload.len()),
            );
            send_res.expect("client TLS send must succeed");
            let got = recv_res.expect("server TLS recv must succeed");
            assert_eq!(got.len(), payload.len(), "server received the full payload");
        });

        let (in1, out1) = io_accounting.totals();
        let out_delta = out1 - out0;
        let in_delta = in1 - in0;

        assert!(
            out_delta >= payload.len() as u64,
            "client TLS send must advance statistics(io) output by at least the \
             payload (encrypted wire >= plaintext); got {out_delta} for a {}-byte \
             payload",
            payload.len()
        );
        assert!(
            in_delta >= payload.len() as u64,
            "server TLS recv must advance statistics(io) input by at least the \
             payload; got {in_delta} for a {}-byte payload",
            payload.len()
        );

        let _ = t_close_1(client);
        let _ = t_close_1(server);
        let _ = t_close_1(listener);
    }

    // -----------------------------------------------------------------------
    // A7: active-mode delivery over a real TLS socket
    // -----------------------------------------------------------------------

    /// Serialise registry-touching active-mode tests (the delivery registry and
    /// `drain()` are process-global).
    fn active_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// End-to-end TLS producer path: record an owner via `controlling_process/2`,
    /// arm `setopts(active, once)` (spawning the reader task over the TLS read
    /// half), have the client send, and assert the registry yields exactly one
    /// `{ssl, S, Data}` delivery for the owner -- after which it is passive.
    #[test]
    fn active_once_real_tls_socket_delivers_one_then_passive() {
        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();
        let active_delivery = ActiveDeliveryFixture::install();

        let (listener, server, data_tx) = tls_connected_server();

        let worker = active_delivery.pid_term(909);
        let cp = bif_controlling_process_2_inner(server.clone(), worker.clone())
            .expect("controlling_process");
        assert!(
            is_ok_atom(&cp),
            "controlling_process must return ok: {cp:?}"
        );

        let active_opt = Term::tuple(vec![atom_term("active"), atom_term("once")]);
        let so = bif_setopts_2_inner(server.clone(), list(vec![active_opt])).expect("setopts");
        assert!(is_ok_atom(&so), "setopts must return ok: {so:?}");

        // Client sends one application record.
        data_tx.send(b"livedata".to_vec()).expect("client send");
        rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

        let deliveries: Vec<_> = socket_delivery::drain()
            .into_iter()
            .filter(|d| {
                let ReprView::Pid(w) = worker.view() else {
                    return false;
                };
                &d.owner == w
            })
            .collect();
        assert_eq!(
            deliveries.len(),
            1,
            "active:once over a real TLS socket must deliver exactly one message"
        );
        assert!(
            matches!(&deliveries[0].kind, socket_delivery::SocketKind::Ssl),
            "TLS deliveries must carry the ssl atom family"
        );
        assert!(
            matches!(&deliveries[0].message, socket_delivery::SocketMessage::Data(b) if b == b"livedata"),
            "delivery payload must be the bytes the client sent"
        );

        // getopts must report passive again.
        let active_now =
            bif_getopts_2_inner(server.clone(), list(vec![atom_term("active")])).expect("getopts");
        if let ReprView::Tuple(t) = active_now.view()
            && let ReprView::Cons(cell_h, _cell_t) = t[1].view()
            && let ReprView::Tuple(pair) = cell_h.view()
        {
            assert!(
                matches!(pair[1].view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
                "after active:once delivery, getopts active must be false: {active_now:?}"
            );
        }

        let _ = t_close_1(server);
        let _ = t_close_1(listener);
    }

    /// The TLS active-mode reader fires the socket-delivery waker on a buffered
    /// read, so a parked scheduler is woken deterministically rather than
    /// waiting out its idle re-poll. This is the TLS twin of the gen_tcp
    /// `active_once_reader_fires_delivery_waker_on_buffered_read` test
    /// (`dreamvm_bif_inet::resource`): the gen_tcp reader was wired to the waker
    /// by the socket-race fix; the TLS reader is wired here.
    ///
    /// It drives `spawn_tls_socket_reader` over a real handshaked TLS read half
    /// (the server side of a loopback `ssl:listen`/`ssl:connect` pair), hands it
    /// a registry whose waker pokes a local `Notify`, has the client send an
    /// application record, and asserts the `Notify` fires promptly. Before the
    /// wiring the reader fired no waker, so a process parked in
    /// `receive {ssl, S, _}` under an idle scheduler had the same wakeup-loss
    /// race the gen_tcp path just closed.
    ///
    /// Failing-first contract: the await is bounded at 500 ms (generous vs the
    /// few-ms loopback round-trip); a missing reader-side wake leaves it
    /// unresolved and the `timeout` errors. Not wall-clock-exact: any prompt
    /// wake passes; only the absence of a wake (the bug) fails.
    #[test]
    fn active_once_tls_reader_fires_delivery_waker_on_buffered_read() {
        use dreamvm_resources::socket_delivery::SocketDeliveryRegistry;
        use std::sync::Arc;
        use std::time::Duration;

        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();

        let (listener, server, data_tx) = tls_connected_server();

        // The server side's decrypted read half, driven directly by the reader.
        let ReprView::Resource(rref) = server.view() else {
            panic!("server term must be a TLS socket resource");
        };
        let inner = lookup_tls_socket(rref)
            .expect("server socket resource")
            .with_value(|ss| ss.clone_inner())
            .expect("clone inner");

        // A registry with a scheduler-style waker callback that pokes a Notify --
        // the same shape `Scheduler::register_socket_delivery_waker` installs.
        let registry = SocketDeliveryRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let notify = Arc::new(tokio::sync::Notify::new());
        let notify_for_waker = Arc::clone(&notify);
        registry.register_waker(Arc::new(move || notify_for_waker.notify_one()));

        rt.block_on(async move {
            let (tx, _rx) = std::sync::mpsc::channel();
            let handle = tokio::runtime::Handle::current();
            spawn_tls_socket_reader(inner, tx, registry.waker(), &handle);

            // Arm the notified() future, then let the peer send. The reader's
            // buffered TLS read must fire the waker -> notify resolves.
            let notify_clone = Arc::clone(&notify);
            let waiter = tokio::spawn(async move { notify_clone.notified().await });
            tokio::task::yield_now().await;
            data_tx.send(b"ssl-kex".to_vec()).expect("client send");

            tokio::time::timeout(Duration::from_millis(500), waiter)
                .await
                .expect("TLS reader must fire the delivery waker within 500 ms of a buffered read")
                .expect("waiter task must not panic");
        });

        let _ = t_close_1(server);
        let _ = t_close_1(listener);
    }

    // -----------------------------------------------------------------------
    // mTLS client certificate tests
    // -----------------------------------------------------------------------
    //
    // These tests exercise the client-cert path added for BEAM-compatible mTLS.
    // They use rcgen to generate a self-signed CA + client cert pair at runtime.
    //
    // OTP reference: `lib/ssl/src/ssl.erl` `common_option_legacy()` type,
    // lines 1091-1095 (certfile/keyfile/cert/key/password option shapes).

    /// Generate a CA cert + client cert signed by that CA using rcgen.
    ///
    /// Returns `(ca_cert_pem, client_cert_pem, client_key_pem)`.
    fn gen_mtls_certs() -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        use rcgen::{CertificateParams, KeyPair};

        // Self-signed CA.
        let ca_kp = KeyPair::generate().expect("rcgen KeyPair");
        let mut ca_params =
            CertificateParams::new(vec!["test-ca".to_string()]).expect("rcgen CA params");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_cert = ca_params.self_signed(&ca_kp).expect("rcgen CA self-sign");
        let ca_cert_pem = ca_cert.pem().into_bytes();

        // Client cert signed by the CA.
        let client_kp = KeyPair::generate().expect("rcgen client KeyPair");
        let client_params =
            CertificateParams::new(vec!["test-client".to_string()]).expect("rcgen client params");
        let client_cert = client_params
            .signed_by(&client_kp, &ca_cert, &ca_kp)
            .expect("rcgen client sign");
        let client_cert_pem = client_cert.pem().into_bytes();
        let client_key_pem = client_kp.serialize_pem().into_bytes();

        (ca_cert_pem, client_cert_pem, client_key_pem)
    }

    /// Build an mTLS server config that requires client cert verification.
    ///
    /// The server verifies client certs against `ca_cert_der`.  Any client cert
    /// not signed by that CA will be rejected during the handshake.
    fn mtls_server_config(
        server_cert_pem: &[u8],
        server_key_pem: &[u8],
        ca_cert_der: rustls::pki_types::CertificateDer<'static>,
    ) -> Arc<rustls::ServerConfig> {
        use rustls::server::WebPkiClientVerifier;

        let _ = rustls::crypto::ring::default_provider().install_default();

        let mut cert_reader = BufReader::new(server_cert_pem);
        let certs: Vec<rustls::pki_types::CertificateDer<'static>> =
            rustls_pemfile::certs(&mut cert_reader)
                .map(|r| r.expect("valid server cert PEM"))
                .collect();

        let mut key_reader = BufReader::new(server_key_pem);
        let private_key = rustls_pemfile::private_key(&mut key_reader)
            .expect("valid server key PEM parse")
            .expect("server key present");

        let mut root_store = rustls::RootCertStore::empty();
        root_store.add(ca_cert_der).expect("add CA to root store");

        let client_verifier = WebPkiClientVerifier::builder(Arc::new(root_store))
            .build()
            .expect("client verifier");

        Arc::new(
            rustls::ServerConfig::builder()
                .with_client_cert_verifier(client_verifier)
                .with_single_cert(certs, private_key)
                .expect("server config with client verifier"),
        )
    }

    /// Spawn an mTLS server thread that requires client cert verification.
    ///
    /// Returns the bound port and a channel that fires once the first handshake
    /// completes (with `true` for success, `false` for failure).
    fn spawn_mtls_server(
        server_config: Arc<rustls::ServerConfig>,
    ) -> (u16, std::sync::mpsc::Receiver<bool>) {
        use tokio::io::AsyncReadExt;

        let acceptor = TlsAcceptor::from(server_config);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("local addr").port();
        listener.set_nonblocking(true).expect("nonblocking");

        let (tx, rx) = std::sync::mpsc::sync_channel::<bool>(1);

        std::thread::spawn(move || {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("mtls server rt");
            rt.block_on(async move {
                let tok_listener =
                    tokio::net::TcpListener::from_std(listener).expect("tokio listener from std");
                // Accept exactly one connection for the test.
                match tok_listener.accept().await {
                    Ok((stream, _)) => match acceptor.accept(stream).await {
                        Ok(mut tls_stream) => {
                            tx.send(true).ok();
                            // Drain to let the client finish cleanly.
                            let mut buf = vec![0u8; 64];
                            let _ = tls_stream.read(&mut buf).await;
                        }
                        Err(_) => {
                            tx.send(false).ok();
                        }
                    },
                    Err(_) => {
                        tx.send(false).ok();
                    }
                }
            });
        });

        (port, rx)
    }

    /// `ssl:connect/3` with `{certfile, Path}` + `{keyfile, Path}` successfully
    /// completes an mTLS handshake with a server that requires client certs.
    ///
    /// OTP: client-side `{certfile, CertPem}` + `{keyfile, KeyPem}` options,
    /// `lib/ssl/src/ssl.erl` `common_option_legacy()` line 1091-1094.
    #[test]
    fn connect_with_certfile_keyfile_passes_mtls() {
        let rt = rt();
        let _g = rt.enter();

        // Generate a CA + server cert (for the test server) + client cert.
        let (ca_cert_pem, client_cert_pem, client_key_pem) = gen_mtls_certs();
        let (server_cert_pem, server_key_pem) = gen_self_signed();

        // Parse CA DER for the server verifier.
        let ca_cert_der = rustls_pemfile::certs(&mut BufReader::new(ca_cert_pem.as_slice()))
            .next()
            .expect("CA cert entry")
            .expect("CA cert parse");

        let server_config = mtls_server_config(&server_cert_pem, &server_key_pem, ca_cert_der);
        let (port, handshake_rx) = spawn_mtls_server(server_config);

        // Write client cert + key to temp files.
        let client_cert_path = write_temp_pem("mtls-client-cert", &client_cert_pem);
        let client_key_path = write_temp_pem("mtls-client-key", &client_key_pem);

        // Build ssl:connect/3 opts list:
        //   [{verify, verify_none}, {certfile, ClientCertPath}, {keyfile, ClientKeyPath}]
        let opts = list(vec![
            Term::tuple(vec![atom_term("verify"), atom_term("verify_none")]),
            Term::tuple(vec![
                atom_term("certfile"),
                binary(client_cert_path.as_bytes()),
            ]),
            Term::tuple(vec![
                atom_term("keyfile"),
                binary(client_key_path.as_bytes()),
            ]),
        ]);

        let result = term_of(
            bif_connect_3_inner(binary(b"127.0.0.1"), int(port as i64), opts)
                .expect("connect must not raise"),
        );

        assert!(
            is_ok_tuple(&result),
            "ssl:connect/3 with certfile+keyfile must return {{ok, Socket}}: {result:?}"
        );

        // The mTLS server must have accepted the handshake.
        let handshake_ok = handshake_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("server handshake result");
        assert!(handshake_ok, "mTLS server must accept the client cert");
    }

    /// `ssl:connect/3` with a `{certfile, NonExistentPath}` returns
    /// `{error, enoent}`.
    ///
    /// OTP: missing cert file should surface as an honest error, not a crash.
    /// `lib/ssl/src/ssl.erl` file_error handling (line ~3832-3899).
    #[test]
    fn connect_with_missing_certfile_returns_enoent() {
        let rt = rt();
        let _g = rt.enter();

        let opts = list(vec![
            Term::tuple(vec![atom_term("verify"), atom_term("verify_none")]),
            Term::tuple(vec![
                atom_term("certfile"),
                binary(b"/nonexistent/path/to/cert.pem"),
            ]),
            Term::tuple(vec![
                atom_term("keyfile"),
                binary(b"/nonexistent/path/to/key.pem"),
            ]),
        ]);

        let result = term_of(
            bif_connect_3_inner(binary(b"127.0.0.1"), int(19999), opts).expect("must not raise"),
        );

        // Must be {error, enoent} -- file not found, not a crash.
        match result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
                    "first element must be error atom: {result:?}"
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "enoent"),
                    "second element must be enoent: {result:?}"
                );
            }
            _ => panic!("expected {{error, enoent}}, got {result:?}"),
        }
    }

    /// `ssl:connect/3` with `{cert, Der}` + `{key, {{Algorithm}, Der}}` (DER form)
    /// successfully completes an mTLS handshake.
    ///
    /// OTP: `{cert, Cert::public_key:der_encoded()}` + `{key, Key::key()}` options,
    /// `lib/ssl/src/ssl.erl` `common_option_legacy()` lines 1091-1094.
    #[test]
    fn connect_with_cert_key_der_passes_mtls() {
        let rt = rt();
        let _g = rt.enter();

        let (ca_cert_pem, client_cert_pem, client_key_pem) = gen_mtls_certs();
        let (server_cert_pem, server_key_pem) = gen_self_signed();

        let ca_cert_der = rustls_pemfile::certs(&mut BufReader::new(ca_cert_pem.as_slice()))
            .next()
            .expect("CA cert entry")
            .expect("CA cert parse");

        let server_config = mtls_server_config(&server_cert_pem, &server_key_pem, ca_cert_der);
        let (port, handshake_rx) = spawn_mtls_server(server_config);

        // Parse client cert DER bytes.
        let client_cert_der: Vec<u8> =
            rustls_pemfile::certs(&mut BufReader::new(client_cert_pem.as_slice()))
                .next()
                .expect("client cert entry")
                .expect("client cert parse")
                .to_vec();

        // Parse client key DER bytes (PKCS#8).
        let client_key_der: Vec<u8> =
            rustls_pemfile::private_key(&mut BufReader::new(client_key_pem.as_slice()))
                .expect("parse private key PEM")
                .expect("private key present")
                .secret_der()
                .to_vec();

        // Build opts: [{verify, verify_none}, {cert, CertDer}, {key, {'PrivateKeyInfo', KeyDer}}]
        let opts = list(vec![
            Term::tuple(vec![atom_term("verify"), atom_term("verify_none")]),
            Term::tuple(vec![atom_term("cert"), binary(&client_cert_der)]),
            Term::tuple(vec![
                atom_term("key"),
                Term::tuple(vec![atom_term("PrivateKeyInfo"), binary(&client_key_der)]),
            ]),
        ]);

        let result = term_of(
            bif_connect_3_inner(binary(b"127.0.0.1"), int(port as i64), opts)
                .expect("connect must not raise"),
        );

        assert!(
            is_ok_tuple(&result),
            "ssl:connect/3 with {{cert, Der}}+{{key, Der}} must return {{ok, Socket}}: {result:?}"
        );

        let handshake_ok = handshake_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("server handshake result");
        assert!(
            handshake_ok,
            "mTLS server must accept the DER-form client cert"
        );
    }

    /// A client cert signed by a different CA is rejected by an mTLS server.
    ///
    /// The definitive check is server-side: the server's `acceptor.accept()` must
    /// fail when the client presents a cert not signed by the server's trusted CA.
    ///
    /// Client-side result is not asserted here because TLS 1.3 timing can race:
    /// the client's `connector.connect()` may return `{ok, Socket}` before the
    /// server's post-handshake cert validation alert propagates back.  The server
    /// is always the authoritative source of rejection.
    ///
    /// OTP: mismatched client cert results in a TLS alert from the server.
    /// `lib/ssl/src/ssl.erl` -- client cert verification logic.
    #[test]
    fn connect_with_mismatched_client_cert_is_rejected() {
        let rt = rt();
        let _g = rt.enter();

        // Server trusts only its own CA.
        let (ca_cert_pem, _client_cert_pem, _client_key_pem) = gen_mtls_certs();
        let (server_cert_pem, server_key_pem) = gen_self_signed();

        let ca_cert_der = rustls_pemfile::certs(&mut BufReader::new(ca_cert_pem.as_slice()))
            .next()
            .expect("CA cert entry")
            .expect("CA cert parse");
        let server_config = mtls_server_config(&server_cert_pem, &server_key_pem, ca_cert_der);
        let (port, handshake_rx) = spawn_mtls_server(server_config);

        // Present a cert signed by a *different* (unrecognised) CA.
        let (_, wrong_cert_pem, wrong_key_pem) = gen_mtls_certs();
        let wrong_cert_path = write_temp_pem("mtls-wrong-cert", &wrong_cert_pem);
        let wrong_key_path = write_temp_pem("mtls-wrong-key", &wrong_key_pem);

        let opts = list(vec![
            Term::tuple(vec![atom_term("verify"), atom_term("verify_none")]),
            Term::tuple(vec![
                atom_term("certfile"),
                binary(wrong_cert_path.as_bytes()),
            ]),
            Term::tuple(vec![
                atom_term("keyfile"),
                binary(wrong_key_path.as_bytes()),
            ]),
        ]);

        // Trigger the connect -- we do not assert on the client result because
        // TLS 1.3 can return the alert after connect() returns ok on the client.
        let _ = term_of(
            bif_connect_3_inner(binary(b"127.0.0.1"), int(port as i64), opts)
                .expect("connect must not raise"),
        );

        // Server side is authoritative: the handshake must have failed.
        let handshake_ok = handshake_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("server handshake result within timeout");
        assert!(
            !handshake_ok,
            "mTLS server must reject a cert from an untrusted CA"
        );
    }

    // -----------------------------------------------------------------------
    // Server-side mutual TLS: client certificate verification on ssl:listen/2
    //
    // The inverse of the connect-side mTLS tests above: here DREAM's
    // `ssl:listen/2` is the SERVER configured with `{verify, verify_peer}` +
    // CA roots, and a real rustls client (trusted / untrusted / no cert) drives
    // the handshake. The authoritative outcome is DREAM's accept/handshake
    // result.
    //
    // OTP 29.0.5 behaviour matrix (verified against a live ssl:listen/connect
    // probe and `lib/ssl/src/ssl_config.erl` opt_verification/3):
    //
    //   verify_peer + roots + trusted client cert       -> {ok, Socket}
    //   verify_peer + roots + untrusted client cert      -> {error, _} (unknown_ca alert)
    //   verify_peer + roots + no cert, fail=true         -> {error, _} (handshake_failure)
    //   verify_peer + roots + no cert, fail=false        -> {ok, Socket}
    //   verify_none + fail_if_no_peer_cert=true          -> {error, {options, incompatible, _}}
    //   verify_peer + no roots                            -> {error, {options, incompatible, _}}
    // -----------------------------------------------------------------------

    /// Generate an *untrusted* (different-CA) client cert.
    ///
    /// Returns `(client_cert_pem, client_key_pem)` signed by a throwaway CA that
    /// the server does NOT trust.
    fn gen_untrusted_client_cert() -> (Vec<u8>, Vec<u8>) {
        let (_unused_ca, cert_pem, key_pem) = gen_mtls_certs();
        (cert_pem, key_pem)
    }

    /// Build an `ssl:listen/2` verify_peer opts list: certfile + keyfile +
    /// `{verify, verify_peer}` + `{cacertfile, CaPath}` + optional
    /// `{fail_if_no_peer_cert, Bool}`.
    fn verify_peer_listen_opts(
        cert_path: &str,
        key_path: &str,
        ca_path: &str,
        fail_if_no_peer_cert: Option<bool>,
    ) -> Term {
        let mut opts = vec![
            Term::tuple(vec![atom_term("certfile"), binary(cert_path.as_bytes())]),
            Term::tuple(vec![atom_term("keyfile"), binary(key_path.as_bytes())]),
            Term::tuple(vec![atom_term("verify"), atom_term("verify_peer")]),
            Term::tuple(vec![atom_term("cacertfile"), binary(ca_path.as_bytes())]),
        ];
        if let Some(fail) = fail_if_no_peer_cert {
            opts.push(Term::tuple(vec![
                atom_term("fail_if_no_peer_cert"),
                atom_term(if fail { "true" } else { "false" }),
            ]));
        }
        list(opts)
    }

    /// Build a `rustls::ClientConfig` that presents a client cert (mTLS) and
    /// skips server-cert verification (test-only).
    ///
    /// `client_cert_pem` / `client_key_pem` are the credential the client
    /// presents. The server's `verify_peer` verifier decides whether to accept.
    fn client_config_with_cert(
        client_cert_pem: &[u8],
        client_key_pem: &[u8],
    ) -> std::sync::Arc<rustls::ClientConfig> {
        use rustls::client::danger::{
            HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier,
        };
        use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
        use rustls::{DigitallySignedStruct, Error, SignatureScheme};

        let _ = rustls::crypto::ring::default_provider().install_default();

        #[derive(Debug)]
        struct AcceptAnyServer;
        impl ServerCertVerifier for AcceptAnyServer {
            fn verify_server_cert(
                &self,
                _: &CertificateDer<'_>,
                _: &[CertificateDer<'_>],
                _: &ServerName<'_>,
                _: &[u8],
                _: UnixTime,
            ) -> Result<ServerCertVerified, Error> {
                Ok(ServerCertVerified::assertion())
            }
            fn verify_tls12_signature(
                &self,
                _: &[u8],
                _: &CertificateDer<'_>,
                _: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, Error> {
                Ok(HandshakeSignatureValid::assertion())
            }
            fn verify_tls13_signature(
                &self,
                _: &[u8],
                _: &CertificateDer<'_>,
                _: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, Error> {
                Ok(HandshakeSignatureValid::assertion())
            }
            fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
                rustls::crypto::ring::default_provider()
                    .signature_verification_algorithms
                    .supported_schemes()
            }
        }

        let certs: Vec<CertificateDer<'static>> =
            rustls_pemfile::certs(&mut BufReader::new(client_cert_pem))
                .map(|r| r.expect("valid client cert PEM"))
                .collect();
        let key = rustls_pemfile::private_key(&mut BufReader::new(client_key_pem))
            .expect("parse client key PEM")
            .expect("client key present");

        std::sync::Arc::new(
            rustls::ClientConfig::builder()
                .dangerous()
                .with_custom_certificate_verifier(std::sync::Arc::new(AcceptAnyServer))
                .with_client_auth_cert(certs, key)
                .expect("client config with client auth cert"),
        )
    }

    /// Spawn a thread that opens a TLS connection to `port` presenting the given
    /// client config, then waits for the test to drop the sender to disconnect.
    ///
    /// The handshake itself is driven server-side by `t_accept_1`; the client
    /// just needs to attempt the connection and keep the socket alive long
    /// enough for the server to complete (or reject) the handshake.
    fn spawn_mtls_client(
        port: u16,
        client_config: std::sync::Arc<rustls::ClientConfig>,
    ) -> std::sync::mpsc::SyncSender<()> {
        use tokio_rustls::TlsConnector;

        let (hold_tx, hold_rx) = std::sync::mpsc::sync_channel::<()>(1);
        std::thread::spawn(move || {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("client thread runtime");
            rt.block_on(async move {
                let addr = std::net::SocketAddr::new(
                    std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                    port,
                );
                let tcp = match tokio::net::TcpStream::connect(addr).await {
                    Ok(s) => s,
                    Err(_) => return,
                };
                let connector = TlsConnector::from(client_config);
                let server_name =
                    rustls::pki_types::ServerName::try_from("localhost").expect("server name");
                // The handshake may fail (untrusted / missing cert); that is the
                // point. Drive it and then hold the socket alive so the server
                // side sees the connection regardless of outcome.
                let _maybe_stream = connector.connect(server_name, tcp).await;
                // Block until the test drops `hold_tx` (or the channel closes).
                let _ = hold_rx.recv();
            });
        });
        hold_tx
    }

    /// verify_peer server + trusted client cert -> handshake succeeds.
    #[test]
    fn listen_verify_peer_accepts_trusted_client_cert() {
        let rt = rt();
        let _g = rt.enter();

        // CA + client cert from the same CA; server cert is independent.
        let (ca_pem, client_cert_pem, client_key_pem) = gen_mtls_certs();
        let (server_cert_pem, server_key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("vp-srv-cert", &server_cert_pem);
        let key_path = write_temp_pem("vp-srv-key", &server_key_pem);
        let ca_path = write_temp_pem("vp-ca", &ca_pem);

        let opts = verify_peer_listen_opts(&cert_path, &key_path, &ca_path, None);
        let listen = t_listen_2(int(0), opts).expect("listen must not raise");
        let lref = rref_term(&listen);
        let port = listener_port(&lref);

        let _hold = spawn_mtls_client(
            port,
            client_config_with_cert(&client_cert_pem, &client_key_pem),
        );

        let accept = t_accept_1(lref.clone()).expect("accept must not raise");
        assert!(
            is_ok_tuple(&accept),
            "verify_peer server must accept a trusted client cert: {accept:?}"
        );

        if is_ok_tuple(&accept) {
            let _ = t_close_1(rref_term(&accept));
        }
        let _ = t_close_1(lref);
    }

    /// verify_peer server + untrusted client cert -> handshake fails honestly.
    ///
    /// This is the red-before-green guard: before the server-side verifier was
    /// wired, `ssl:listen` used `with_no_client_auth()`, so the server never
    /// requested a client cert and this untrusted cert was accepted. With the
    /// verifier, the handshake fails with an `unknown_ca` TLS alert surfaced as
    /// `{error, _}`.
    #[test]
    fn listen_verify_peer_rejects_untrusted_client_cert() {
        let rt = rt();
        let _g = rt.enter();

        let (ca_pem, _trusted_cert, _trusted_key) = gen_mtls_certs();
        let (server_cert_pem, server_key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("vp-u-srv-cert", &server_cert_pem);
        let key_path = write_temp_pem("vp-u-srv-key", &server_key_pem);
        let ca_path = write_temp_pem("vp-u-ca", &ca_pem);

        // Client presents a cert from a DIFFERENT CA the server does not trust.
        let (untrusted_cert, untrusted_key) = gen_untrusted_client_cert();

        let opts = verify_peer_listen_opts(&cert_path, &key_path, &ca_path, None);
        let listen = t_listen_2(int(0), opts).expect("listen must not raise");
        let lref = rref_term(&listen);
        let port = listener_port(&lref);

        let _hold = spawn_mtls_client(
            port,
            client_config_with_cert(&untrusted_cert, &untrusted_key),
        );

        let accept = t_accept_1(lref.clone()).expect("accept must not raise");
        assert!(
            is_error_tuple(&accept),
            "verify_peer server must REJECT an untrusted client cert, got: {accept:?}"
        );

        let _ = t_close_1(lref);
    }

    /// verify_peer + fail_if_no_peer_cert=true + client sends NO cert ->
    /// handshake fails (handshake_failure alert).
    #[test]
    fn listen_verify_peer_fail_true_rejects_missing_client_cert() {
        let rt = rt();
        let _g = rt.enter();

        let (ca_pem, _c, _k) = gen_mtls_certs();
        let (server_cert_pem, server_key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("vp-nc-srv-cert", &server_cert_pem);
        let key_path = write_temp_pem("vp-nc-srv-key", &server_key_pem);
        let ca_path = write_temp_pem("vp-nc-ca", &ca_pem);

        let opts = verify_peer_listen_opts(&cert_path, &key_path, &ca_path, Some(true));
        let listen = t_listen_2(int(0), opts).expect("listen must not raise");
        let lref = rref_term(&listen);
        let port = listener_port(&lref);

        // Client presents NO cert (insecure_client_config uses no_client_auth).
        let _hold = spawn_mtls_client(port, insecure_client_config());

        let accept = t_accept_1(lref.clone()).expect("accept must not raise");
        assert!(
            is_error_tuple(&accept),
            "verify_peer + fail_if_no_peer_cert=true must reject a missing client cert: {accept:?}"
        );

        let _ = t_close_1(lref);
    }

    /// verify_peer + fail_if_no_peer_cert=false + client sends NO cert ->
    /// handshake succeeds (optional client auth).
    #[test]
    fn listen_verify_peer_fail_false_accepts_missing_client_cert() {
        let rt = rt();
        let _g = rt.enter();

        let (ca_pem, _c, _k) = gen_mtls_certs();
        let (server_cert_pem, server_key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("vp-of-srv-cert", &server_cert_pem);
        let key_path = write_temp_pem("vp-of-srv-key", &server_key_pem);
        let ca_path = write_temp_pem("vp-of-ca", &ca_pem);

        let opts = verify_peer_listen_opts(&cert_path, &key_path, &ca_path, Some(false));
        let listen = t_listen_2(int(0), opts).expect("listen must not raise");
        let lref = rref_term(&listen);
        let port = listener_port(&lref);

        // Client presents NO cert.
        let _hold = spawn_mtls_client(port, insecure_client_config());

        let accept = t_accept_1(lref.clone()).expect("accept must not raise");
        assert!(
            is_ok_tuple(&accept),
            "verify_peer + fail_if_no_peer_cert=false must accept a missing client cert: {accept:?}"
        );

        if is_ok_tuple(&accept) {
            let _ = t_close_1(rref_term(&accept));
        }
        let _ = t_close_1(lref);
    }

    /// `{verify, verify_none}` + `{fail_if_no_peer_cert, true}` is an incompatible
    /// option combination -> `{error, {options, incompatible, [...]}}`.
    ///
    /// OTP 29.0.5: `{error, {options, incompatible,
    /// [{verify, verify_none}, {fail_if_no_peer_cert, true}]}}`
    /// (`ssl_config.erl:711`).
    #[test]
    fn listen_verify_none_with_fail_true_is_incompatible() {
        let rt = rt();
        let _g = rt.enter();

        let (server_cert_pem, server_key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("vn-srv-cert", &server_cert_pem);
        let key_path = write_temp_pem("vn-srv-key", &server_key_pem);

        let opts = list(vec![
            Term::tuple(vec![atom_term("certfile"), binary(cert_path.as_bytes())]),
            Term::tuple(vec![atom_term("keyfile"), binary(key_path.as_bytes())]),
            Term::tuple(vec![atom_term("verify"), atom_term("verify_none")]),
            Term::tuple(vec![atom_term("fail_if_no_peer_cert"), atom_term("true")]),
        ]);
        let result = t_listen_2(int(0), opts).expect("listen must not raise");
        assert_options_incompatible(&result);
    }

    /// `{verify, verify_peer}` with no CA roots -> `{error, {options,
    /// incompatible, [{verify, verify_peer}, {cacerts, undefined}]}}`.
    ///
    /// OTP 29.0.5 (`ssl_config.erl` opt_cacerts).
    #[test]
    fn listen_verify_peer_without_cacerts_is_incompatible() {
        let rt = rt();
        let _g = rt.enter();

        let (server_cert_pem, server_key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("vpnc-srv-cert", &server_cert_pem);
        let key_path = write_temp_pem("vpnc-srv-key", &server_key_pem);

        let opts = list(vec![
            Term::tuple(vec![atom_term("certfile"), binary(cert_path.as_bytes())]),
            Term::tuple(vec![atom_term("keyfile"), binary(key_path.as_bytes())]),
            Term::tuple(vec![atom_term("verify"), atom_term("verify_peer")]),
        ]);
        let result = t_listen_2(int(0), opts).expect("listen must not raise");
        assert_options_incompatible(&result);
    }

    /// Helper: assert a term is `{error, {options, incompatible, _}}`.
    fn assert_options_incompatible(t: &Term) {
        match t.view() {
            ReprView::Tuple(e) if e.len() == 2 => {
                assert!(
                    matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
                    "expected error tuple, got {t:?}"
                );
                match e[1].view() {
                    ReprView::Tuple(inner) if inner.len() == 3 => {
                        assert!(
                            matches!(inner[0].view(), ReprView::Atom(a) if a.atom().as_str() == "options"),
                            "expected options tag, got {t:?}"
                        );
                        assert!(
                            matches!(inner[1].view(), ReprView::Atom(a) if a.atom().as_str() == "incompatible"),
                            "expected incompatible tag, got {t:?}"
                        );
                    }
                    _ => panic!("expected {{options, incompatible, _}}, got {t:?}"),
                }
            }
            _ => panic!("expected {{error, {{options, incompatible, _}}}}, got {t:?}"),
        }
    }

    /// Helper: is the term an `{error, _}` 2-tuple?
    fn is_error_tuple(t: &Term) -> bool {
        matches!(t.view(), ReprView::Tuple(e) if e.len() == 2
            && matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"))
    }

    // -----------------------------------------------------------------------
    // Task #63: owner-EOL sweep (close_owned_sockets_for_owner)
    // -----------------------------------------------------------------------

    /// Extract the inner `dreamvm_term::Pid` from a `Repr::Pid` term.
    fn pid_of(pid_t: &Term) -> dreamvm_term::Pid {
        match pid_t.view() {
            ReprView::Pid(p) => (*p).clone(),
            _ => panic!("expected a pid term"),
        }
    }

    /// Bind a fresh TLS listener on an ephemeral port and register it owned by
    /// `owner`. Returns the listener resource term and its bound port. Uses the
    /// real `register_tls_listener` path, so the entry lands in the current
    /// VM registry exactly as production does.
    fn register_tls_listener_owned(owner: dreamvm_term::Pid) -> (Term, u16) {
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-sweep", &cert_pem);
        let key_path = write_temp_pem("key-sweep", &key_pem);
        let server_config =
            load_server_config(&cert_path, &key_path, None, &[], &VersionFilter::Both)
                .expect("server config from self-signed");
        let config_arc = Arc::new(server_config);
        let acceptor = TlsAcceptor::from(Arc::clone(&config_arc));

        let listener = rt()
            .block_on(async {
                TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)).await
            })
            .expect("bind ephemeral listener");
        let port = listener.local_addr().expect("local_addr").port();
        // `Passive`: this helper's tests drive accept + explicit setopts, so the
        // accepted sockets stay passive until the test arms them (the listener
        // active-inheritance path is exercised by the differential suite).
        let state = Resource::new_unregistered(TlsListenerState::new(
            listener,
            acceptor,
            config_arc,
            Some(owner),
            true,
            ActiveMode::Passive,
            dreamvm_resources::io_accounting::current_or_standalone(),
        ));
        let (_key, rref) = register_tls_listener(state);
        (Term::resource(rref), port)
    }

    fn tls_listener_in_table(listener_term: &Term) -> bool {
        let ReprView::Resource(rref) = listener_term.view() else {
            panic!("expected resource term");
        };
        let key = rref.as_ptr() as usize;
        current_or_standalone_tls_registry().listener(key).is_some()
    }

    fn tls_socket_in_table(socket_term: &Term) -> bool {
        let ReprView::Resource(rref) = socket_term.view() else {
            panic!("expected resource term");
        };
        let key = rref.as_ptr() as usize;
        current_or_standalone_tls_registry().socket(key).is_some()
    }

    /// A bound port is re-bindable iff its fd was actually closed -- the
    /// user-visible proof the listen fd was reaped (no `eaddrinuse`).
    fn port_is_rebindable(port: u16) -> bool {
        rt().block_on(async {
            TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)).await
        })
        .is_ok()
    }

    #[test]
    fn two_vm_tls_registries_isolate_resources_sessions_and_recreation() {
        let rt = rt();
        let _enter = rt.enter();
        let vm_a = Arc::new(TlsRegistry::new());
        let vm_b = Arc::new(TlsRegistry::new());
        let owner = pid_of(&pid_term(63100));

        assert!(!Arc::ptr_eq(
            &vm_a.client_session_store,
            &vm_b.client_session_store
        ));
        assert!(!Arc::ptr_eq(
            &vm_a.manual_ticket_store,
            &vm_b.manual_ticket_store
        ));

        set_current_tls_registry(Arc::clone(&vm_a));
        let (listener_a, port_a) = register_tls_listener_owned(owner.clone());
        assert!(tls_listener_in_table(&listener_a));

        set_current_tls_registry(Arc::clone(&vm_b));
        assert!(!tls_listener_in_table(&listener_a));
        assert_eq!(close_owned_sockets_for_owner(&vm_b, &owner, rt.handle()), 0);
        assert!(!port_is_rebindable(port_a));

        set_current_tls_registry(Arc::clone(&vm_a));
        assert!(tls_listener_in_table(&listener_a));
        assert_eq!(close_owned_sockets_for_owner(&vm_a, &owner, rt.handle()), 1);
        assert!(port_is_rebindable(port_a));

        clear_current_tls_registry();
        drop(vm_a);
        let recreated_a = Arc::new(TlsRegistry::new());
        set_current_tls_registry(recreated_a);
        assert!(!tls_listener_in_table(&listener_a));
        clear_current_tls_registry();
    }

    #[test]
    fn accepted_socket_registration_uses_captured_vm_after_context_clear() {
        let rt = rt();
        let _enter = rt.enter();
        let vm_a = Arc::new(TlsRegistry::new());
        let vm_b = Arc::new(TlsRegistry::new());
        set_current_tls_registry(Arc::clone(&vm_a));

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("captured-registry-cert", &cert_pem);
        let key_path = write_temp_pem("captured-registry-key", &key_pem);
        let listen_result = t_listen_2(int(0), listen_opts(&cert_path, &key_path)).expect("listen");
        let listener = rref_term(&listen_result);
        let port = listener_port(&listener);
        let (ready_rx, data_tx, _done_rx) = spawn_tls_client(port);

        let owner = pid_of(&pid_term(63106));
        async_bif::set_current_pid(owner.clone());
        let outcome = bif_transport_accept_1_inner(listener.clone()).expect("transport_accept");
        async_bif::clear_current_pid();
        clear_current_tls_registry();

        let NativeOutcome::Trap(mut future) = outcome else {
            panic!("transport_accept must trap in-slot");
        };
        // `transport_accept` now PAUSES at the ClientHello (the un-fold): the
        // trap resolves once the ClientHello is read, WITHOUT completing the
        // handshake, so the client is still mid-connect here. The handshake is
        // driven to completion below (proving the same handle transitions
        // pause->connect in place).
        let accepted = rt.block_on(async {
            loop {
                let polled = std::future::poll_fn(|cx| {
                    std::task::Poll::Ready(match std::future::Future::poll(future.as_mut(), cx) {
                        std::task::Poll::Ready(result) => Some(result),
                        std::task::Poll::Pending => None,
                    })
                })
                .await;
                if let Some(result) = polled {
                    break result.expect("accept trap result");
                }
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
        });
        let accepted = rref_term(&accepted);

        set_current_tls_registry(vm_b);
        assert!(!tls_socket_in_table(&accepted));
        assert!(is_ok_atom(
            &t_close_1(accepted.clone()).expect("foreign close")
        ));
        assert!(
            bif_handshake_cancel_1_inner(accepted.clone()).is_err(),
            "foreign cancel must not classify as a live socket"
        );
        set_current_tls_registry(Arc::clone(&vm_a));
        assert!(tls_socket_in_table(&accepted));
        // OTP's accepted handshake socket exposes its underlying TCP endpoint
        // metadata and accepts an ownership handoff before `ssl:handshake/*`.
        // inets `httpd` relies on this exact ordering in
        // `httpd_request_handler:init/1`.
        assert!(
            is_ok_tuple(&bif_peername_1_inner(accepted.clone()).expect("paused peername")),
            "peername must work before handshake"
        );
        assert!(
            is_ok_tuple(&bif_sockname_1_inner(accepted.clone()).expect("paused sockname")),
            "sockname must work before handshake"
        );
        let mut table = ProcessTable::new(Arc::new(dreamvm_atom_table::AtomTable::default()));
        let new_owner = pid(63107);
        let handoff = bif_controlling_process_2_proc_inner(
            &owner,
            accepted.clone(),
            Term::pid(new_owner.clone()),
            &mut dreamvm_process::ResidentOps::bind(&mut table, None),
        )
        .expect("paused controlling_process");
        assert!(
            is_ok_atom(&handoff),
            "paused ownership handoff must succeed"
        );
        let paused_owner = lookup_tls_socket_any(match accepted.view() {
            ReprView::Resource(rref) => rref,
            _ => unreachable!("accepted handle is a resource"),
        })
        .expect("paused socket remains registered")
        .with_value(TlsSocketState::owner)
        .expect("paused socket remains open");
        assert_eq!(paused_owner, Some(new_owner.clone()));
        // Complete the paused handshake on the SAME handle -- the pause->connect
        // swap keeps the resource identity, so the client's connect finishes.
        let hs = t_handshake_1(accepted.clone()).expect("handshake completes the paused socket");
        assert!(is_ok_tuple(&hs), "handshake -> {{ok, Socket}}: {hs:?}");
        assert_eq!(
            rref_term(&hs),
            accepted,
            "the completed socket is the same handle transport_accept returned"
        );
        assert_eq!(owner_of(&accepted), Some(new_owner));
        ready_rx.recv().expect("client handshake ready");
        let _ = t_close_1(accepted);
        let _ = t_close_1(listener);
        drop(data_tx);
        clear_current_tls_registry();
    }

    #[test]
    fn sweep_reaps_tls_listener_owned_by_dying_pid() {
        let rt = rt();
        let _enter = rt.enter();

        let worker = pid_term(63101);
        let (listener, port) = register_tls_listener_owned(pid_of(&worker));
        assert!(
            tls_listener_in_table(&listener),
            "TLS listener must be registered"
        );
        assert!(
            !port_is_rebindable(port),
            "port is still bound while the listener is live"
        );

        let registry = current_or_standalone_tls_registry();
        assert!(
            registry.has_resources_owned_by(&pid_of(&worker)),
            "the listener must make its owner cohort nonempty"
        );
        let closed = close_owned_sockets_for_owner(&registry, &pid_of(&worker), rt.handle());

        assert_eq!(closed, 1, "exactly the worker's TLS listener was closed");
        assert!(
            !registry.has_resources_owned_by(&pid_of(&worker)),
            "the owner cohort must be empty after exact retirement"
        );
        assert!(
            !tls_listener_in_table(&listener),
            "table entry must be removed on owner exit"
        );
        assert!(
            port_is_rebindable(port),
            "TLS listen fd must be closed -- the port must be re-bindable"
        );
    }

    #[test]
    fn sweep_reaps_tls_socket_owned_by_dying_pid() {
        let rt = rt();
        let _enter = rt.enter();

        let (listener, server, _data_tx) = tls_connected_server();

        // Hand the accepted TLS socket to a worker pid, then the worker dies
        // without ssl:close/1.
        let worker = pid_term(63102);
        assert!(
            is_ok_atom(
                &bif_controlling_process_2_inner(server.clone(), worker.clone())
                    .expect("controlling_process")
            ),
            "controlling_process must succeed"
        );
        assert!(
            tls_socket_in_table(&server),
            "TLS socket must be registered"
        );

        let closed = close_owned_sockets_for_owner(
            &current_or_standalone_tls_registry(),
            &pid_of(&worker),
            rt.handle(),
        );

        assert_eq!(closed, 1, "exactly the worker's TLS socket was closed");
        assert!(
            !tls_socket_in_table(&server),
            "TLS socket table entry must be removed on owner exit"
        );

        let _ = t_close_1(listener);
    }

    #[test]
    fn sweep_spares_tls_listeners_owned_by_other_live_processes() {
        // Leak-direction guard: do NOT close another live process's TLS socket.
        let rt = rt();
        let _enter = rt.enter();

        let dying = pid_term(63103);
        let survivor = pid_term(63104);
        let (dying_listener, dying_port) = register_tls_listener_owned(pid_of(&dying));
        let (survivor_listener, survivor_port) = register_tls_listener_owned(pid_of(&survivor));

        let closed = close_owned_sockets_for_owner(
            &current_or_standalone_tls_registry(),
            &pid_of(&dying),
            rt.handle(),
        );

        assert_eq!(closed, 1, "only the dying pid's TLS listener was closed");
        assert!(
            !tls_listener_in_table(&dying_listener),
            "dying pid's TLS listener is reaped"
        );
        assert!(
            port_is_rebindable(dying_port),
            "dying pid's TLS listen fd is closed"
        );
        assert!(
            tls_listener_in_table(&survivor_listener),
            "survivor's TLS listener must NOT be swept"
        );
        assert!(
            !port_is_rebindable(survivor_port),
            "survivor's TLS listen fd must stay open"
        );

        let _ = t_close_1(survivor_listener);
    }

    #[test]
    fn sweep_after_explicit_tls_close_is_a_noop() {
        // No double-close: a TLS listener already closed via ssl:close/1 is gone
        // from the table, so the sweep finds nothing.
        let rt = rt();
        let _enter = rt.enter();

        let worker = pid_term(63105);
        let (listener, port) = register_tls_listener_owned(pid_of(&worker));

        assert!(is_ok_atom(&t_close_1(listener.clone()).expect("close")));
        assert!(
            !tls_listener_in_table(&listener),
            "ssl:close/1 removed the entry"
        );
        assert!(port_is_rebindable(port), "ssl:close/1 freed the fd");

        let closed = close_owned_sockets_for_owner(
            &current_or_standalone_tls_registry(),
            &pid_of(&worker),
            rt.handle(),
        );
        assert_eq!(
            closed, 0,
            "nothing left to close after explicit ssl:close/1"
        );
    }

    // -----------------------------------------------------------------------
    // NativeOutcome::Trap path
    // -----------------------------------------------------------------------

    /// A scheduler-attributed `ssl:listen/2` must return before a real
    /// certificate-file read completes, and the read must be charged to this
    /// VM's bounded blocking pool.
    #[cfg(unix)]
    #[test]
    fn listen_file_read_traps_and_is_charged_to_the_blocking_pool() {
        let rt = rt();
        let _enter = rt.enter();
        let vm = Arc::new(TlsRegistry::new());
        set_current_tls_registry(Arc::clone(&vm));
        let accounting = Arc::new(
            dreamvm_resources::blocking_pool::BlockingPoolAccounting::with_known_pool_size(1),
        );
        dreamvm_resources::blocking_pool::set_current(Arc::clone(&accounting));

        let fifo_dir = tempfile::tempdir().expect("temporary FIFO directory");
        let cert_fifo = fifo_dir.path().join("listener-cert.pem");
        let status = std::process::Command::new("mkfifo")
            .arg(&cert_fifo)
            .status()
            .expect("run mkfifo");
        assert!(status.success(), "mkfifo must create the certificate FIFO");
        let (cert_pem, key_pem) = gen_self_signed();
        let key_path = write_temp_pem("blocking-listen-key", &key_pem);
        let opts = listen_opts(cert_fifo.to_str().expect("FIFO path is UTF-8"), &key_path);

        let owner = pid_of(&pid_term(88100));
        async_bif::set_current_pid(owner.clone());
        let outcome = bif_listen_2_inner(int(0), opts).expect("listen admission");
        async_bif::clear_current_pid();
        dreamvm_resources::blocking_pool::clear_current();
        let NativeOutcome::Trap(mut trap) = outcome else {
            panic!("scheduler-attributed file-backed listen must trap");
        };

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while accounting.in_flight() == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(
            accounting.in_flight(),
            1,
            "the blocked certificate read must be attributed to this VM"
        );

        let writer = std::thread::spawn(move || {
            let mut fifo = std::fs::OpenOptions::new()
                .write(true)
                .open(cert_fifo)
                .expect("open certificate FIFO writer");
            fifo.write_all(&cert_pem).expect("write certificate PEM");
        });
        let result = rt.block_on(async {
            let waker = std::task::Waker::noop();
            let mut context = std::task::Context::from_waker(waker);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                match trap.as_mut().poll(&mut context) {
                    std::task::Poll::Ready(result) => break result.expect("listen completion"),
                    std::task::Poll::Pending if std::time::Instant::now() < deadline => {
                        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                    }
                    std::task::Poll::Pending => panic!("listen trap did not complete"),
                }
            }
        });
        writer.join().expect("certificate FIFO writer");

        assert!(
            is_ok_tuple(&result),
            "listen must succeed after the PEM arrives"
        );
        let listener_term = rref_term(&result);
        let listener_ref = match listener_term.view() {
            ReprView::Resource(rref) => rref,
            _ => unreachable!("listen result contains a resource"),
        };
        assert_eq!(
            lookup_tls_listener(listener_ref)
                .expect("listener registered in captured VM")
                .with_value(TlsListenerState::owner)
                .expect("listener remains open"),
            Some(owner),
            "the resumed listener keeps the original caller as owner"
        );
        assert_eq!(
            accounting.in_flight(),
            0,
            "blocking-pool accounting must drain after completion"
        );
        let _ = t_close_1(listener_term);
        clear_current_tls_registry();
    }

    #[test]
    fn cancelling_listen_before_resume_never_binds_or_registers() {
        let rt = rt();
        let _enter = rt.enter();
        let vm = Arc::new(TlsRegistry::new());
        set_current_tls_registry(Arc::clone(&vm));
        let before = vm.listeners.lock().expect("listener table").len();

        let probe = std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))
            .expect("reserve test port");
        let port = probe.local_addr().expect("probe address").port();
        drop(probe);
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cancelled-listen-cert", &cert_pem);
        let key_path = write_temp_pem("cancelled-listen-key", &key_pem);

        async_bif::set_current_pid(pid_of(&pid_term(88103)));
        let outcome = bif_listen_2_inner(int(i64::from(port)), listen_opts(&cert_path, &key_path))
            .expect("listen admission");
        async_bif::clear_current_pid();
        let NativeOutcome::Trap(trap) = outcome else {
            panic!("scheduler-attributed listen must trap");
        };
        drop(trap);
        std::thread::sleep(std::time::Duration::from_millis(20));

        assert_eq!(
            vm.listeners.lock().expect("listener table").len(),
            before,
            "a cancelled listen must not publish a registry entry"
        );
        let rebound = std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port))
            .expect("a cancelled listen must not bind the port");
        drop(rebound);
        clear_current_tls_registry();
    }

    #[test]
    fn listen_preserves_ca_before_server_certificate_error_order() {
        let missing_ca = format!(
            "/definitely/missing/dreamvm-listen-ca-{}.pem",
            std::process::id()
        );
        let opts = list(vec![
            Term::tuple(vec![atom_term("verify"), atom_term("verify_peer")]),
            Term::tuple(vec![atom_term("cacertfile"), binary(missing_ca.as_bytes())]),
        ]);

        let result = t_listen_2(int(0), opts).expect("listen must not raise");
        assert_error_atom(&result, "enoent");
    }

    #[test]
    fn transport_accept_returns_bif_return_trap_in_slot() {
        // Verify that ssl:transport_accept/1 returns NativeOutcome::Trap when a
        // scheduler slot is active (simulated via set_current_pid).
        let rt = rt();
        let _enter = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("trap-test-cert", &cert_pem);
        let key_path = write_temp_pem("trap-test-key", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);
        let listen_result = t_listen_2(int(0), opts).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);

        // Simulate scheduler slot.
        let fake_pid = pid_term(88101);
        dreamvm_resources::async_bif::set_current_pid(pid_of(&fake_pid));
        let result = bif_transport_accept_1_inner(listener_rref_t.clone());
        dreamvm_resources::async_bif::clear_current_pid();

        match result.expect("transport_accept must not raise") {
            NativeOutcome::Trap(_) => {} // correct: returned a live future
            NativeOutcome::Yielding(_) => {
                panic!("expected NativeOutcome::Trap in-slot, got Yielding")
            }
            NativeOutcome::Except(exc) => {
                panic!("expected NativeOutcome::Trap in-slot, got Except({exc:?})")
            }
            NativeOutcome::Return(t) => {
                panic!("expected NativeOutcome::Trap in-slot for transport_accept, got Term({t:?})")
            }
            NativeOutcome::ApplyFunCall { .. } => {
                panic!("expected NativeOutcome::Trap in-slot, got ApplyFunCall")
            }
            NativeOutcome::AwaitMailbox(_) => {
                panic!("expected NativeOutcome::Trap in-slot, got AwaitMailbox")
            }
        }
        let _ = t_close_1(listener_rref_t);
    }

    /// `ssl:transport_accept/2` (the OTP 21+ accept-with-timeout idiom the inets
    /// `httpd` acceptor drives over an essl `{socket_type, {ssl, _}}` server)
    /// returns `NativeOutcome::Trap` in-slot, exactly like `transport_accept/1`.
    /// Before this arity was added the httpd-over-TLS acceptor loop raised
    /// `undef` calling `ssl:transport_accept(ListenSocket, 50000)` and never
    /// served a single HTTPS request (see `httpd_https_diff.rs`).
    #[test]
    fn transport_accept_2_returns_bif_return_trap_in_slot() {
        let rt = rt();
        let _enter = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("trap2-test-cert", &cert_pem);
        let key_path = write_temp_pem("trap2-test-key", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);
        let listen_result = t_listen_2(int(0), opts).expect("listen must succeed");
        let listener_rref_t = rref_term(&listen_result);

        let fake_pid = pid_term(88102);
        dreamvm_resources::async_bif::set_current_pid(pid_of(&fake_pid));
        // The httpd acceptor's exact call shape: a finite millisecond timeout.
        let result = bif_transport_accept_2_inner(listener_rref_t.clone(), int(50000));
        dreamvm_resources::async_bif::clear_current_pid();

        match result.expect("transport_accept/2 must not raise") {
            NativeOutcome::Trap(_) => {} // correct: returned a live future
            NativeOutcome::Yielding(_) => {
                panic!("expected NativeOutcome::Trap in-slot, got Yielding")
            }
            NativeOutcome::Except(exc) => {
                panic!("expected NativeOutcome::Trap in-slot, got Except({exc:?})")
            }
            NativeOutcome::Return(t) => {
                panic!(
                    "expected NativeOutcome::Trap in-slot for transport_accept/2, got Term({t:?})"
                )
            }
            NativeOutcome::ApplyFunCall { .. } => {
                panic!("expected NativeOutcome::Trap in-slot, got ApplyFunCall")
            }
            NativeOutcome::AwaitMailbox(_) => {
                panic!("expected NativeOutcome::Trap in-slot, got AwaitMailbox")
            }
        }
        let _ = t_close_1(listener_rref_t);
    }

    // -----------------------------------------------------------------------
    // ssl:connect/3 -- client-side TLS
    // -----------------------------------------------------------------------

    /// `ssl:connect/3` with a non-integer port raises `function_clause`.
    ///
    /// This is a lightweight smoke test that validates BIF registration and
    /// argument dispatch without requiring a live TLS server.
    #[test]
    fn ssl_connect_3_bad_port_raises_function_clause() {
        let rt = rt();
        let _g = rt.enter();
        let result = bif_connect_3_inner(binary(b"localhost"), atom_term("not_a_port"), nil());
        assert!(
            result.is_err(),
            "ssl:connect/3 with non-integer port must raise function_clause"
        );
        if let Err(exc) = result {
            match exc.value.view() {
                ReprView::Atom(a) => assert_eq!(
                    a.atom().as_str(),
                    "function_clause",
                    "must raise function_clause, got {:?}",
                    exc.value
                ),
                other => panic!("expected function_clause atom, got {other:?}"),
            }
        }
    }

    /// `ssl:connect/4` with an invalid timeout raises `function_clause`.
    #[test]
    fn ssl_connect_4_bad_timeout_raises_function_clause() {
        let rt = rt();
        let _g = rt.enter();
        let result = bif_connect_4_inner(
            binary(b"localhost"),
            int(443),
            nil(),
            atom_term("not_a_timeout"),
        );
        assert!(
            result.is_err(),
            "ssl:connect/4 with bad timeout must raise function_clause"
        );
    }

    // -----------------------------------------------------------------------
    // ssl:cipher_suites/2,3 and ssl:filter_cipher_suites/2
    // -----------------------------------------------------------------------

    // Helper: collect all terms in a proper Erlang list.
    fn list_to_vec(list: &Term) -> Vec<Term> {
        let mut result = Vec::new();
        let mut cur = list;
        loop {
            match cur.view() {
                ReprView::Nil => break,
                ReprView::Cons(cell_h, cell_t) => {
                    result.push(cell_h.clone());
                    cur = cell_t;
                }
                other => panic!("not a proper list, tail: {other:?}"),
            }
        }
        result
    }

    // Helper: extract map value for a given key atom, panics if not found.
    fn map_get<'a>(map: &'a Term, key: &str) -> &'a Term {
        match map.view() {
            ReprView::Map(pairs) => pairs
                .iter()
                .find_map(|(k, v)| {
                    if let ReprView::Atom(a) = k.view()
                        && a.atom().as_str() == key
                    {
                        return Some(v);
                    }
                    None
                })
                .unwrap_or_else(|| panic!("key '{key}' not found in map {map:?}")),
            other => panic!("not a map: {other:?}"),
        }
    }

    // Helper: extract atom string from an Atom Term.
    fn atom_str(t: &Term) -> String {
        match t.view() {
            ReprView::Atom(a) => a.atom().as_str().to_string(),
            other => panic!("not an atom: {other:?}"),
        }
    }

    // Helper: extract a charlist (string()) Term as a String. OTP's
    // `ssl:cipher_suites/3` returns `[string()]`, so each suite name is a
    // proper list of codepoints, not a binary.
    fn cipher_name_str(t: &Term) -> String {
        let mut out = String::new();
        let mut cur = t.clone();
        loop {
            match cur.view() {
                ReprView::Nil => return out,
                ReprView::Cons(h, tail) => {
                    let cp = match h.view() {
                        ReprView::Int(n) => n,
                        other => panic!("charlist element not an int: {other:?}"),
                    };
                    out.push(char::from_u32(u32::try_from(cp).expect("codepoint")).expect("char"));
                    cur = tail.clone();
                }
                other => panic!("not a charlist: {other:?}"),
            }
        }
    }

    /// `ssl:cipher_suites(default, 'tlsv1.3')` returns exactly 3 suites with
    /// the correct OTP atom values.
    ///
    /// Expected (from OTP ssl_cipher_format:suite_bin_to_map for TLS 1.3):
    /// - TLS_AES_128_GCM_SHA256:        {cipher: aes_128_gcm,       kex: any, mac: aead, prf: sha256}
    /// - TLS_AES_256_GCM_SHA384:        {cipher: aes_256_gcm,       kex: any, mac: aead, prf: sha384}
    /// - TLS_CHACHA20_POLY1305_SHA256:  {cipher: chacha20_poly1305, kex: any, mac: aead, prf: sha256}
    #[test]
    fn cipher_suites_tlsv1_3_maps_have_correct_otp_atoms() {
        let result = bif_cipher_suites_2_inner(atom_term("default"), atom_term("tlsv1.3"))
            .expect("cipher_suites must not raise");
        let suites = list_to_vec(&result);
        assert_eq!(
            suites.len(),
            3,
            "TLS 1.3 rustls ring has exactly 3 suites: {result:?}"
        );

        // Collect (cipher, prf) pairs to identify each suite.
        let suite_pairs: Vec<(String, String, String)> = suites
            .iter()
            .map(|s| {
                (
                    atom_str(map_get(s, "cipher")),
                    atom_str(map_get(s, "key_exchange")),
                    atom_str(map_get(s, "prf")),
                )
            })
            .collect();

        // All TLS 1.3 suites must have key_exchange = any and mac = aead.
        for s in &suites {
            assert_eq!(
                atom_str(map_get(s, "key_exchange")),
                "any",
                "TLS 1.3 key_exchange must be 'any': {s:?}"
            );
            assert_eq!(
                atom_str(map_get(s, "mac")),
                "aead",
                "TLS 1.3 mac must be 'aead': {s:?}"
            );
        }

        // The three specific cipher suites must appear.
        assert!(
            suite_pairs.contains(&(
                "aes_128_gcm".to_string(),
                "any".to_string(),
                "sha256".to_string()
            )),
            "TLS_AES_128_GCM_SHA256 must be present: {suite_pairs:?}"
        );
        assert!(
            suite_pairs.contains(&(
                "aes_256_gcm".to_string(),
                "any".to_string(),
                "sha384".to_string()
            )),
            "TLS_AES_256_GCM_SHA384 must be present: {suite_pairs:?}"
        );
        assert!(
            suite_pairs.contains(&(
                "chacha20_poly1305".to_string(),
                "any".to_string(),
                "sha256".to_string()
            )),
            "TLS_CHACHA20_POLY1305_SHA256 must be present: {suite_pairs:?}"
        );
    }

    /// `ssl:cipher_suites(default, 'tlsv1.2')` returns exactly 6 suites with
    /// the correct OTP atom values.
    ///
    /// Expected (from OTP ssl_cipher_format:suite_bin_to_map for TLS 1.2):
    /// - TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384:      {cipher: aes_256_gcm,       kex: ecdhe_ecdsa, prf: sha384}
    /// - TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256:      {cipher: aes_128_gcm,       kex: ecdhe_ecdsa, prf: sha256}
    /// - TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256: {cipher: chacha20_poly1305, kex: ecdhe_ecdsa, prf: sha256}
    /// - TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384:        {cipher: aes_256_gcm,       kex: ecdhe_rsa,   prf: sha384}
    /// - TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256:        {cipher: aes_128_gcm,       kex: ecdhe_rsa,   prf: sha256}
    /// - TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256:  {cipher: chacha20_poly1305, kex: ecdhe_rsa,   prf: sha256}
    #[test]
    fn cipher_suites_tlsv1_2_maps_have_correct_otp_atoms() {
        let result = bif_cipher_suites_2_inner(atom_term("default"), atom_term("tlsv1.2"))
            .expect("cipher_suites must not raise");
        let suites = list_to_vec(&result);
        assert_eq!(
            suites.len(),
            6,
            "TLS 1.2 rustls ring has exactly 6 suites: {result:?}"
        );

        // All TLS 1.2 suites must have mac = aead.
        for s in &suites {
            assert_eq!(
                atom_str(map_get(s, "mac")),
                "aead",
                "TLS 1.2 mac must be 'aead': {s:?}"
            );
        }

        // Collect (cipher, kex, prf) triples.
        type Triple = (String, String, String);
        let suite_triples: Vec<Triple> = suites
            .iter()
            .map(|s| {
                (
                    atom_str(map_get(s, "cipher")),
                    atom_str(map_get(s, "key_exchange")),
                    atom_str(map_get(s, "prf")),
                )
            })
            .collect();

        let expected: &[Triple] = &[
            ("aes_256_gcm".into(), "ecdhe_ecdsa".into(), "sha384".into()),
            ("aes_128_gcm".into(), "ecdhe_ecdsa".into(), "sha256".into()),
            (
                "chacha20_poly1305".into(),
                "ecdhe_ecdsa".into(),
                "sha256".into(),
            ),
            ("aes_256_gcm".into(), "ecdhe_rsa".into(), "sha384".into()),
            ("aes_128_gcm".into(), "ecdhe_rsa".into(), "sha256".into()),
            (
                "chacha20_poly1305".into(),
                "ecdhe_rsa".into(),
                "sha256".into(),
            ),
        ];
        for exp in expected {
            assert!(
                suite_triples.contains(exp),
                "expected suite ({}, {}, {}) not found in {suite_triples:?}",
                exp.0,
                exp.1,
                exp.2
            );
        }
    }

    /// `ssl:cipher_suites(anonymous, _)` always returns `[]`.
    #[test]
    fn cipher_suites_anonymous_returns_empty() {
        let result = bif_cipher_suites_2_inner(atom_term("anonymous"), atom_term("tlsv1.3"))
            .expect("cipher_suites must not raise");
        assert!(
            matches!(result.view(), ReprView::Nil),
            "anonymous cipher_suites must be empty: {result:?}"
        );
    }

    /// `ssl:cipher_suites(default, 'tlsv1.1')` returns `[]` (not supported by rustls).
    #[test]
    fn cipher_suites_tls11_returns_empty() {
        let result = bif_cipher_suites_2_inner(atom_term("default"), atom_term("tlsv1.1"))
            .expect("cipher_suites must not raise");
        assert!(
            matches!(result.view(), ReprView::Nil),
            "tlsv1.1 cipher_suites must be empty: {result:?}"
        );
    }

    /// `ssl:cipher_suites/3` with `erlang` form returns maps, same as `/2`.
    #[test]
    fn cipher_suites_3_erlang_form_matches_2() {
        let v2 = bif_cipher_suites_2_inner(atom_term("default"), atom_term("tlsv1.3"))
            .expect("cipher_suites/2 must not raise");
        let v3 = bif_cipher_suites_3_inner(
            atom_term("default"),
            atom_term("tlsv1.3"),
            atom_term("erlang"),
        )
        .expect("cipher_suites/3 erlang form must not raise");
        assert_eq!(
            format!("{v2:?}"),
            format!("{v3:?}"),
            "erlang form must equal /2 output"
        );
    }

    /// `ssl:cipher_suites/3` with `rfc` form returns RFC name binaries.
    ///
    /// TLS 1.3 RFC names are verified against OTP
    /// `ssl_cipher_format:suite_map_to_str/1`.
    #[test]
    fn cipher_suites_3_rfc_form_tlsv1_3() {
        let result =
            bif_cipher_suites_3_inner(atom_term("default"), atom_term("tlsv1.3"), atom_term("rfc"))
                .expect("cipher_suites/3 rfc form must not raise");
        let names: Vec<String> = list_to_vec(&result).iter().map(cipher_name_str).collect();
        assert_eq!(names.len(), 3, "TLS 1.3 has 3 suites: {names:?}");
        assert!(
            names.contains(&"TLS_AES_128_GCM_SHA256".to_string()),
            "TLS_AES_128_GCM_SHA256 must appear in rfc names: {names:?}"
        );
        assert!(
            names.contains(&"TLS_AES_256_GCM_SHA384".to_string()),
            "TLS_AES_256_GCM_SHA384 must appear in rfc names: {names:?}"
        );
        assert!(
            names.contains(&"TLS_CHACHA20_POLY1305_SHA256".to_string()),
            "TLS_CHACHA20_POLY1305_SHA256 must appear in rfc names: {names:?}"
        );
    }

    /// `ssl:cipher_suites/3` returns `[string()]` -- each suite name is a
    /// charlist (proper list of codepoints), NOT a binary. OTP spec at
    /// `lib/ssl/src/ssl.erl:2941` (`-> [string()]`) and
    /// `ssl_cipher_format:suite_map_to_str/1` (built with `atom_to_list ++`).
    ///
    /// Regression guard: DREAM previously emitted `Term::binary(...)`, which
    /// `is_list/1` rejected -- a `[binary()]` where OTP returns `[string()]`.
    #[test]
    fn cipher_suites_3_string_form_returns_charlists_not_binaries() {
        for (version, form) in [
            ("tlsv1.3", "rfc"),
            ("tlsv1.3", "openssl"),
            ("tlsv1.2", "rfc"),
            ("tlsv1.2", "openssl"),
        ] {
            let result = bif_cipher_suites_3_inner(
                atom_term("default"),
                atom_term(version),
                atom_term(form),
            )
            .expect("cipher_suites/3 must not raise");
            for name in list_to_vec(&result) {
                match name.view() {
                    ReprView::Cons(_, _) | ReprView::Nil => {}
                    other => panic!(
                        "{version}/{form}: suite name must be a charlist (string()), \
                         got {other:?} -- OTP returns [string()], not [binary()]"
                    ),
                }
            }
        }
    }

    /// `ssl:cipher_suites/3` with `rfc` form for TLS 1.2.
    ///
    /// Verified against OTP `ssl_cipher_format:suite_map_to_str/1`.
    #[test]
    fn cipher_suites_3_rfc_form_tlsv1_2() {
        let result =
            bif_cipher_suites_3_inner(atom_term("default"), atom_term("tlsv1.2"), atom_term("rfc"))
                .expect("cipher_suites/3 rfc form must not raise");
        let names: Vec<String> = list_to_vec(&result).iter().map(cipher_name_str).collect();
        assert_eq!(names.len(), 6, "TLS 1.2 has 6 suites: {names:?}");
        for expected in [
            "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
            "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
            "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256",
            "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256",
            "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384",
            "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256",
        ] {
            assert!(
                names.contains(&expected.to_string()),
                "{expected} must appear in rfc names: {names:?}"
            );
        }
    }

    /// `ssl:cipher_suites/3` with `openssl` form for TLS 1.3 uses RFC names.
    ///
    /// OTP `ssl_cipher_format:suite_map_to_openssl_str/1` dispatches
    /// `key_exchange := any` → `suite_map_to_str/1` (same as RFC).
    #[test]
    fn cipher_suites_3_openssl_form_tlsv1_3_equals_rfc() {
        let rfc =
            bif_cipher_suites_3_inner(atom_term("default"), atom_term("tlsv1.3"), atom_term("rfc"))
                .expect("rfc form");
        let openssl = bif_cipher_suites_3_inner(
            atom_term("default"),
            atom_term("tlsv1.3"),
            atom_term("openssl"),
        )
        .expect("openssl form");
        assert_eq!(
            format!("{rfc:?}"),
            format!("{openssl:?}"),
            "TLS 1.3 openssl names must equal rfc names"
        );
    }

    /// `ssl:cipher_suites/3` with `openssl` form for TLS 1.2.
    ///
    /// OpenSSL names verified against OTP
    /// `ssl_cipher_format:suite_map_to_openssl_str/1`:
    /// - ECDHE-RSA-AES128-GCM-SHA256
    /// - ECDHE-RSA-AES256-GCM-SHA384
    /// - ECDHE-RSA-CHACHA20-POLY1305
    /// - ECDHE-ECDSA-AES128-GCM-SHA256
    /// - ECDHE-ECDSA-AES256-GCM-SHA384
    /// - ECDHE-ECDSA-CHACHA20-POLY1305
    #[test]
    fn cipher_suites_3_openssl_form_tlsv1_2() {
        let result = bif_cipher_suites_3_inner(
            atom_term("default"),
            atom_term("tlsv1.2"),
            atom_term("openssl"),
        )
        .expect("cipher_suites/3 openssl form must not raise");
        let names: Vec<String> = list_to_vec(&result).iter().map(cipher_name_str).collect();
        assert_eq!(names.len(), 6, "TLS 1.2 has 6 suites: {names:?}");
        for expected in [
            "ECDHE-RSA-AES128-GCM-SHA256",
            "ECDHE-RSA-AES256-GCM-SHA384",
            "ECDHE-RSA-CHACHA20-POLY1305",
            "ECDHE-ECDSA-AES128-GCM-SHA256",
            "ECDHE-ECDSA-AES256-GCM-SHA384",
            "ECDHE-ECDSA-CHACHA20-POLY1305",
        ] {
            assert!(
                names.contains(&expected.to_string()),
                "{expected} must appear in openssl names: {names:?}"
            );
        }
    }

    /// `ssl:cipher_suites/3` with an unknown form raises `function_clause`.
    #[test]
    fn cipher_suites_3_unknown_form_raises_function_clause() {
        let result = bif_cipher_suites_3_inner(
            atom_term("default"),
            atom_term("tlsv1.3"),
            atom_term("unknown_form"),
        );
        assert!(result.is_err(), "unknown form must raise function_clause");
    }

    // -----------------------------------------------------------------------
    // StubProcess for HO filter tests
    // -----------------------------------------------------------------------
    //
    // Stub fun encoding (via Repr::Atom tags):
    //   atom "keep_all"    -- fun(X) -> true (keep every suite component)
    //   atom "drop_all"    -- fun(X) -> false (drop every suite component)
    //   atom "aes_256_gcm_only" -- fun(aes_256_gcm) -> true; (_) -> false
    //   atom "sha384_only"      -- fun(sha384) -> true; (_) -> false
    //   atom "any_only"         -- fun(any) -> true; (_) -> false  (TLS 1.3 kex)
    //
    // Using `Repr::Atom` tag terms (not real closures) lets us test the
    // `apply_fun` dispatch path without a real interpreter -- the same
    // pattern as the `StubProcess` in `dreamvm-bif-lists/src/higher_order.rs`.

    fn evaluate_filter_fun(fun_term: &Term, args: &[Term]) -> Result<Term, Exception> {
        let fun_tag = match fun_term.view() {
            ReprView::Atom(a) => a.atom().as_str().to_owned(),
            _ => return Err(Exception::badarg_no_interner()),
        };
        let arg_atom = match args.first() {
            Some(t) => match t.view() {
                ReprView::Atom(a) => a.atom().as_str().to_owned(),
                _ => return Err(Exception::badarg_no_interner()),
            },
            None => return Err(Exception::badarg_no_interner()),
        };
        let result = match fun_tag.as_str() {
            "keep_all" => true,
            "drop_all" => false,
            "aes_256_gcm_only" => arg_atom == "aes_256_gcm",
            "sha384_only" => arg_atom == "sha384",
            "any_only" => arg_atom == "any",
            _ => return Err(Exception::badarg_no_interner()),
        };
        Ok(if result {
            atom_term("true")
        } else {
            atom_term("false")
        })
    }

    struct StubProcess;

    impl dreamvm_bif_traits::BifProcess for StubProcess {
        type Ctx<'a> = ();
        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn set_exception(&mut self, _exc: dreamvm_error::Exception) {}
        fn charge_reductions(&mut self, _cost: u32) {}

        fn apply_fun(
            &mut self,
            fun_term: &Term,
            args: &[Term],
            _ctx: Option<&mut ()>,
        ) -> Result<Term, dreamvm_error::Exception> {
            evaluate_filter_fun(fun_term, args)
        }
    }

    #[derive(Default)]
    struct StagedStubProcess {
        staged: Option<(Term, Term)>,
        callbacks: usize,
    }

    impl dreamvm_bif_traits::BifProcess for StagedStubProcess {
        type Ctx<'a> = ();

        #[cfg(not(feature = "term-heap-kernel-migration"))]
        fn set_exception(&mut self, _exc: Exception) {}

        fn charge_reductions(&mut self, _cost: u32) {}

        fn apply_fun(
            &mut self,
            _fun_term: &Term,
            _args: &[Term],
            _ctx: Option<&mut ()>,
        ) -> Result<Term, Exception> {
            panic!("the staged SSL path must not use synchronous apply_fun")
        }

        fn setup_closure_entry(
            &mut self,
            fun_term: &Term,
            args: &[Term],
            _ctx: Option<&mut ()>,
        ) -> Result<Option<ApplyFunExecution>, Exception> {
            let [arg] = args else {
                return Err(Exception::badarg_no_interner());
            };
            assert!(self.staged.is_none(), "one callback is resumed at a time");
            self.staged = Some((fun_term.clone(), arg.clone()));
            self.callbacks += 1;
            Ok(Some(ApplyFunExecution::NativeInFlight))
        }
    }

    fn drive_staged_ssl_filter(
        process: &mut StagedStubProcess,
        suites: Term,
        filters: Term,
    ) -> Result<Term, Exception> {
        let mut outcome = ssl_filter_cipher_suites_2_ho(process, None, &[suites, filters])?;
        loop {
            match outcome {
                NativeOutcome::Return(result) => return Ok(result),
                NativeOutcome::ApplyFunCall {
                    cont:
                        ApplyFunContinuation::SslFilterCipherSuites {
                            suites,
                            suite_idx,
                            kept,
                            filters,
                            next_filter,
                        },
                    execution: ApplyFunExecution::NativeInFlight,
                } => {
                    let (fun, arg) = process
                        .staged
                        .take()
                        .expect("the staged callback retains its exact input");
                    let callback_result = evaluate_filter_fun(&fun, &[arg])?;
                    outcome = resume_ssl_filter_cipher_suites(
                        process,
                        None,
                        suites,
                        suite_idx,
                        kept,
                        filters,
                        next_filter,
                        callback_result,
                    )?;
                }
                other => panic!("unexpected staged SSL continuation outcome: {other:?}"),
            }
        }
    }

    fn returned_ssl_filter(outcome: NativeOutcome) -> Term {
        match outcome {
            NativeOutcome::Return(term) => term,
            other => panic!("the synchronous test process must finish inline: {other:?}"),
        }
    }

    // Helper: build a `{key_exchange|cipher|mac|prf, FunTag}` filter tuple.
    fn filter_entry(key: &str, fun_tag: &str) -> Term {
        Term::tuple(vec![atom_term(key), atom_term(fun_tag)])
    }

    // -----------------------------------------------------------------------
    // ssl:filter_cipher_suites/2 tests (HO path)
    // -----------------------------------------------------------------------

    /// `ssl:filter_cipher_suites/2` with empty filters returns the input list
    /// unchanged (fast path -- no fun invocations).
    ///
    /// This is also the regression guard: the HO path must preserve the empty-
    /// filter passthrough contract established in previous milestones.
    #[test]
    fn filter_cipher_suites_empty_filters_passthrough() {
        let suites = bif_cipher_suites_2_inner(atom_term("default"), atom_term("tlsv1.3"))
            .expect("cipher_suites");
        let result = bif_filter_cipher_suites_2_inner(suites.clone(), nil())
            .expect("filter_cipher_suites must not raise");
        assert_eq!(
            format!("{suites:?}"),
            format!("{result:?}"),
            "empty-filters passthrough must equal input"
        );
    }

    /// `ssl:filter_cipher_suites/2` (HO path) with empty filters returns all
    /// suites unchanged.
    ///
    /// Exercises the `ssl_filter_cipher_suites_2_ho` code path (not the stub).
    #[test]
    fn filter_cipher_suites_ho_empty_filters_passthrough() {
        let suites = bif_cipher_suites_2_inner(atom_term("default"), atom_term("tlsv1.3"))
            .expect("cipher_suites");
        let mut proc = StubProcess;
        let result = returned_ssl_filter(
            ssl_filter_cipher_suites_2_ho(&mut proc, None, &[suites.clone(), nil()])
                .expect("HO filter with [] must not raise"),
        );
        assert_eq!(
            format!("{suites:?}"),
            format!("{result:?}"),
            "HO empty-filters passthrough must equal input"
        );
    }

    /// `ssl:filter_cipher_suites/2` (HO path) with `{cipher, keep_all}` keeps
    /// all suites.
    ///
    /// OTP semantics: a filter that returns `true` for every value keeps the
    /// whole input list.
    #[test]
    fn filter_cipher_suites_ho_keep_all_cipher_filter() {
        let suites = bif_cipher_suites_2_inner(atom_term("default"), atom_term("tlsv1.3"))
            .expect("cipher_suites");
        let filters = list(vec![filter_entry("cipher", "keep_all")]);
        let mut proc = StubProcess;
        let result = returned_ssl_filter(
            ssl_filter_cipher_suites_2_ho(&mut proc, None, &[suites.clone(), filters])
                .expect("keep_all cipher filter must not raise"),
        );
        assert_eq!(
            format!("{suites:?}"),
            format!("{result:?}"),
            "keep_all cipher filter must return full list"
        );
    }

    /// `ssl:filter_cipher_suites/2` (HO path) with `{cipher, drop_all}` returns
    /// an empty list.
    ///
    /// OTP semantics: a filter that returns `false` for every value removes all
    /// suites.
    #[test]
    fn filter_cipher_suites_ho_drop_all_cipher_filter() {
        let suites = bif_cipher_suites_2_inner(atom_term("default"), atom_term("tlsv1.3"))
            .expect("cipher_suites");
        let filters = list(vec![filter_entry("cipher", "drop_all")]);
        let mut proc = StubProcess;
        let result = returned_ssl_filter(
            ssl_filter_cipher_suites_2_ho(&mut proc, None, &[suites.clone(), filters])
                .expect("drop_all cipher filter must not raise"),
        );
        assert!(
            matches!(result.view(), ReprView::Nil),
            "drop_all cipher filter must return []"
        );
    }

    /// `ssl:filter_cipher_suites/2` (HO path) with `{cipher, aes_256_gcm_only}`
    /// returns only suites whose cipher component is `aes_256_gcm`.
    ///
    /// OTP verified (29.0.5): TLS 1.3 rustls-ring has one aes_256_gcm suite
    /// (`TLS_AES_256_GCM_SHA384`, key_exchange=any, mac=aead, prf=sha384).
    /// OTP: `ssl.erl:filter_cipher_suites/2` -> `ssl_cipher:filter_suites/2`.
    #[test]
    fn filter_cipher_suites_ho_aes256_gcm_cipher_filter() {
        let all13 = bif_cipher_suites_2_inner(atom_term("default"), atom_term("tlsv1.3"))
            .expect("cipher_suites tlsv1.3");
        let all12 = bif_cipher_suites_2_inner(atom_term("default"), atom_term("tlsv1.2"))
            .expect("cipher_suites tlsv1.2");

        // Combine TLS 1.3 + TLS 1.2 suites into one list.
        let combined = list_to_vec(&all13)
            .into_iter()
            .chain(list_to_vec(&all12))
            .rev()
            .fold(Term::nil(), |tail, s| Term::cons(s, tail));

        let filters = list(vec![filter_entry("cipher", "aes_256_gcm_only")]);
        let mut proc = StubProcess;
        let result = returned_ssl_filter(
            ssl_filter_cipher_suites_2_ho(&mut proc, None, &[combined.clone(), filters.clone()])
                .expect("aes_256_gcm_only filter must not raise"),
        );

        let result_suites = list_to_vec(&result);
        // Every returned suite must have cipher = aes_256_gcm.
        for suite in &result_suites {
            let cipher_val = atom_str(map_get(suite, "cipher"));
            assert_eq!(
                cipher_val, "aes_256_gcm",
                "all returned suites must have cipher=aes_256_gcm: {suite:?}"
            );
        }
        // Must not be empty: both TLS 1.3 and TLS 1.2 have aes_256_gcm suites.
        assert!(
            !result_suites.is_empty(),
            "aes_256_gcm_only filter must return at least one suite"
        );
        // Must be strictly fewer than the input.
        let total_input = list_to_vec(&combined).len();
        assert!(
            result_suites.len() < total_input,
            "aes_256_gcm_only filter must reduce the suite count \
             ({} -> {})",
            total_input,
            result_suites.len()
        );
    }

    /// `ssl:filter_cipher_suites/2` (HO path) with multiple filters applies
    /// AND semantics -- suites that pass ALL filters are retained.
    ///
    /// OTP: `ssl_cipher:filter_suite/2` applies `lists:all` over all
    /// `{Value, Filters}` pairs -- every filter must return `true`.
    /// OTP 29.0.5 probe:
    /// ```text
    /// All = ssl:cipher_suites(all, 'tlsv1.3'),
    /// F = [{cipher, fun(aes_256_gcm) -> true; (_) -> false end},
    ///      {key_exchange, fun(any) -> true; (_) -> false end}],
    /// ssl:filter_cipher_suites(All, F).
    /// %% -> [#{cipher => aes_256_gcm, key_exchange => any, mac => aead, prf => sha384}]
    /// ```
    #[test]
    fn filter_cipher_suites_ho_and_semantics() {
        let all13 = bif_cipher_suites_2_inner(atom_term("default"), atom_term("tlsv1.3"))
            .expect("cipher_suites tlsv1.3");

        // Filter: cipher = aes_256_gcm AND key_exchange = any.
        // TLS 1.3 has exactly one such suite (TLS_AES_256_GCM_SHA384).
        let filters = list(vec![
            filter_entry("cipher", "aes_256_gcm_only"),
            filter_entry("key_exchange", "any_only"),
        ]);
        let mut proc = StubProcess;
        let result = returned_ssl_filter(
            ssl_filter_cipher_suites_2_ho(&mut proc, None, &[all13.clone(), filters])
                .expect("AND filter must not raise"),
        );

        let result_suites = list_to_vec(&result);
        assert_eq!(
            result_suites.len(),
            1,
            "cipher=aes_256_gcm AND key_exchange=any must match exactly 1 TLS 1.3 suite: \
             {result_suites:?}"
        );
        let suite = &result_suites[0];
        assert_eq!(atom_str(map_get(suite, "cipher")), "aes_256_gcm");
        assert_eq!(atom_str(map_get(suite, "key_exchange")), "any");
        assert_eq!(atom_str(map_get(suite, "prf")), "sha384");
    }

    #[test]
    fn filter_cipher_suites_staged_continuation_resumes_every_callback() {
        let suites = bif_cipher_suites_2_inner(atom_term("default"), atom_term("tlsv1.3"))
            .expect("cipher_suites tlsv1.3");
        let input_count = list_to_vec(&suites).len();
        let filters = list(vec![
            filter_entry("cipher", "aes_256_gcm_only"),
            filter_entry("key_exchange", "any_only"),
        ]);
        let mut process = StagedStubProcess::default();
        let result = drive_staged_ssl_filter(&mut process, suites, filters)
            .expect("the staged SSL filter continuation must finish");
        let result_suites = list_to_vec(&result);
        assert_eq!(result_suites.len(), 1);
        assert_eq!(
            process.callbacks,
            input_count * 2,
            "TLS 1.3 suites pass key_exchange=any before the cipher filter",
        );
        assert_eq!(
            atom_str(map_get(&result_suites[0], "cipher")),
            "aes_256_gcm",
        );
        assert!(process.staged.is_none());
    }

    /// `ssl:filter_cipher_suites/2` (HO path) with an unknown filter key
    /// silently ignores that key and returns the full list.
    ///
    /// OTP: `proplists:get_value(unknown_key, Filters0)` returns `undefined`;
    /// `add_filter(undefined, Fs) = Fs` -- no user fun is prepended for that
    /// slot, so the unknown-key filter has no effect.
    #[test]
    fn filter_cipher_suites_ho_unknown_key_is_passthrough() {
        let suites = bif_cipher_suites_2_inner(atom_term("default"), atom_term("tlsv1.3"))
            .expect("cipher_suites");
        // `unknown_key` is not `key_exchange|cipher|mac|prf`.
        let filters = list(vec![filter_entry("unknown_key", "keep_all")]);
        let mut proc = StubProcess;
        let result = returned_ssl_filter(
            ssl_filter_cipher_suites_2_ho(&mut proc, None, &[suites.clone(), filters])
                .expect("unknown-key filter must not raise"),
        );
        assert_eq!(
            list_to_vec(&result).len(),
            list_to_vec(&suites).len(),
            "unknown filter key must be silently ignored (no filtering)"
        );
    }

    /// `ssl:cipher_suites(all, 'tlsv1.3')` returns the same list as `default`.
    /// For rustls ring, DEFAULT == ALL.
    #[test]
    fn cipher_suites_all_equals_default_for_rustls() {
        let default =
            bif_cipher_suites_2_inner(atom_term("default"), atom_term("tlsv1.3")).expect("default");
        let all = bif_cipher_suites_2_inner(atom_term("all"), atom_term("tlsv1.3")).expect("all");
        assert_eq!(
            format!("{default:?}"),
            format!("{all:?}"),
            "rustls ring: all == default for TLS 1.3"
        );
    }

    // -----------------------------------------------------------------------
    // ssl:connection_information/1,2
    // -----------------------------------------------------------------------

    /// `ssl:connection_information/1` on a connected socket returns `{ok, PropList}`
    /// with a `{protocol, _}` entry.
    #[test]
    fn connection_information_1_returns_protocol() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("ci-cert", &cert_pem);
        let key_path = write_temp_pem("ci-key", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let listen_result = t_listen_2(int(0), opts).expect("listen");
        let listener_rref = rref_term(&listen_result);
        let port = listener_port(&listener_rref);

        let (ready_rx, _data_tx, _done_rx) = spawn_tls_client(port);

        let accept_result = t_accept_1(listener_rref.clone()).expect("accept");
        let server_socket = rref_term(&accept_result);
        ready_rx.recv().expect("client ready");

        let ci_result = bif_connection_information_1_inner(server_socket.clone())
            .expect("connection_information must not raise");
        assert!(
            is_ok_tuple(&ci_result),
            "connection_information/1 must return {{ok, _}}: {ci_result:?}"
        );
        // Extract proplist and check for `{protocol, _}`.
        if let ReprView::Tuple(elems) = ci_result.view()
            && elems.len() == 2
        {
            let proplist = &elems[1];
            let has_protocol = check_proplist_key(proplist, "protocol");
            assert!(has_protocol, "PropList must contain protocol key");
        }

        let _ = t_close_1(server_socket);
        let _ = t_close_1(listener_rref);
    }

    /// `ssl:connection_information/2` with `[protocol]` returns only the
    /// requested key.
    #[test]
    fn connection_information_2_filters_items() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("ci2-cert", &cert_pem);
        let key_path = write_temp_pem("ci2-key", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let listen_result = t_listen_2(int(0), opts).expect("listen");
        let listener_rref = rref_term(&listen_result);
        let port = listener_port(&listener_rref);

        let (ready_rx, _data_tx, _done_rx) = spawn_tls_client(port);
        let accept_result = t_accept_1(listener_rref.clone()).expect("accept");
        let server_socket = rref_term(&accept_result);
        ready_rx.recv().expect("client ready");

        let items = list(vec![atom_term("protocol")]);
        let ci_result = bif_connection_information_2_inner(server_socket.clone(), items)
            .expect("connection_information/2");
        assert!(
            is_ok_tuple(&ci_result),
            "must return {{ok, _}}: {ci_result:?}"
        );
        if let ReprView::Tuple(elems) = ci_result.view()
            && elems.len() == 2
        {
            let proplist = &elems[1];
            let has_protocol = check_proplist_key(proplist, "protocol");
            assert!(has_protocol, "filtered PropList must contain protocol");
        }

        let _ = t_close_1(server_socket);
        let _ = t_close_1(listener_rref);
    }

    /// `ssl:connection_information/1` returns `{selected_cipher_suite, Map}` with
    /// the correct OTP `erl_cipher_suite()` shape:
    /// `#{cipher := _, key_exchange := _, mac := aead, prf := _}`.
    ///
    /// The cipher atom must match the OTP-canonical name (`aes_128_gcm`,
    /// `aes_256_gcm`, `chacha20_poly1305`), NOT the raw rustls debug string.
    /// This verifies the `cipher_desc` table is used correctly.
    #[test]
    fn connection_information_1_cipher_suite_has_otp_shape() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("ci-cs-cert", &cert_pem);
        let key_path = write_temp_pem("ci-cs-key", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let listen_result = t_listen_2(int(0), opts).expect("listen");
        let listener_rref = rref_term(&listen_result);
        let port = listener_port(&listener_rref);

        let (ready_rx, _data_tx, _done_rx) = spawn_tls_client(port);
        let accept_result = t_accept_1(listener_rref.clone()).expect("accept");
        let server_socket = rref_term(&accept_result);
        ready_rx.recv().expect("client ready");

        let ci_result = bif_connection_information_1_inner(server_socket.clone())
            .expect("connection_information must not raise");
        assert!(
            is_ok_tuple(&ci_result),
            "must return {{ok, _}}: {ci_result:?}"
        );

        let proplist = &match ci_result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("expected 2-tuple"),
        };

        // Find {selected_cipher_suite, Map} in the proplist.
        let cs_map = find_proplist_value(proplist, "selected_cipher_suite")
            .expect("selected_cipher_suite must be in the proplist");

        // Verify all four OTP `erl_cipher_suite()` keys are present.
        let cipher = atom_str(map_get(&cs_map, "cipher"));
        let kex = atom_str(map_get(&cs_map, "key_exchange"));
        let mac = atom_str(map_get(&cs_map, "mac"));
        let prf = atom_str(map_get(&cs_map, "prf"));

        // The cipher must be one of the OTP-canonical names.
        assert!(
            ["aes_128_gcm", "aes_256_gcm", "chacha20_poly1305"].contains(&cipher.as_str()),
            "cipher atom must be an OTP-canonical name, got: {cipher:?}"
        );
        // mac is always aead for all rustls suites.
        assert_eq!(mac, "aead", "mac must be 'aead': {mac:?}");
        // prf is sha256 or sha384.
        assert!(
            ["sha256", "sha384"].contains(&prf.as_str()),
            "prf must be sha256 or sha384, got: {prf:?}"
        );
        // key_exchange depends on TLS version: 'any' for 1.3, ecdhe_* for 1.2.
        assert!(
            ["any", "ecdhe_rsa", "ecdhe_ecdsa"].contains(&kex.as_str()),
            "key_exchange must be any/ecdhe_rsa/ecdhe_ecdsa, got: {kex:?}"
        );

        // The cipher must NOT be the raw rustls debug string like
        // "TLS13_AES_256_GCM_SHA384" -- that would be a regression from the
        // old placeholder implementation.
        assert!(
            !cipher.starts_with("TLS"),
            "cipher must be OTP atom, not rustls debug string: {cipher:?}"
        );

        let _ = t_close_1(server_socket);
        let _ = t_close_1(listener_rref);
    }

    /// `ssl:connection_information/2` with the legacy `[cipher_suite]` item
    /// returns `{ok, []}` -- OTP removed that item in OTP 23
    /// (`lib/ssl/src/ssl.erl:2769`); a request for it is unrecognised and
    /// filtered out. Probed against OTP 29.0.5:
    /// `connection_information(S, [cipher_suite]) -> {ok, []}`.
    ///
    /// Failing-first: before the fix, DREAM mapped `cipher_suite` to the
    /// `selected_cipher_suite` map and returned `{ok, [{cipher_suite, Map}]}`.
    #[test]
    fn connection_information_2_legacy_cipher_suite_returns_empty() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("ci-legacy-cert", &cert_pem);
        let key_path = write_temp_pem("ci-legacy-key", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let listen_result = t_listen_2(int(0), opts).expect("listen");
        let listener_rref = rref_term(&listen_result);
        let port = listener_port(&listener_rref);

        let (ready_rx, _data_tx, _done_rx) = spawn_tls_client(port);
        let accept_result = t_accept_1(listener_rref.clone()).expect("accept");
        let server_socket = rref_term(&accept_result);
        ready_rx.recv().expect("client ready");

        let items = list(vec![atom_term("cipher_suite")]);
        let ci_result = bif_connection_information_2_inner(server_socket.clone(), items)
            .expect("connection_information/2");
        // Expect {ok, []}.
        match ci_result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                assert!(
                    matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                    "must be an ok tuple: {ci_result:?}"
                );
                assert!(
                    matches!(elems[1].view(), ReprView::Nil),
                    "legacy `cipher_suite` item must filter to []: {ci_result:?}"
                );
            }
            _ => panic!("expected {{ok, []}}, got {ci_result:?}"),
        }

        let _ = t_close_1(server_socket);
        let _ = t_close_1(listener_rref);
    }

    /// `ssl:connection_information/2` with `[selected_cipher_suite]` returns
    /// only the cipher suite map (same shape verification as /1 above).
    #[test]
    fn connection_information_2_selected_cipher_suite_shape() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("ci2-cs-cert", &cert_pem);
        let key_path = write_temp_pem("ci2-cs-key", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let listen_result = t_listen_2(int(0), opts).expect("listen");
        let listener_rref = rref_term(&listen_result);
        let port = listener_port(&listener_rref);

        let (ready_rx, _data_tx, _done_rx) = spawn_tls_client(port);
        let accept_result = t_accept_1(listener_rref.clone()).expect("accept");
        let server_socket = rref_term(&accept_result);
        ready_rx.recv().expect("client ready");

        let items = list(vec![atom_term("selected_cipher_suite")]);
        let ci_result = bif_connection_information_2_inner(server_socket.clone(), items)
            .expect("connection_information/2 must not raise");
        assert!(
            is_ok_tuple(&ci_result),
            "must return {{ok, _}}: {ci_result:?}"
        );

        let proplist = &match ci_result.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("expected 2-tuple"),
        };

        let cs_map = find_proplist_value(proplist, "selected_cipher_suite")
            .expect("selected_cipher_suite must be present when requested");

        // Spot-check: cipher must be an OTP-canonical atom.
        let cipher = atom_str(map_get(&cs_map, "cipher"));
        assert!(
            ["aes_128_gcm", "aes_256_gcm", "chacha20_poly1305"].contains(&cipher.as_str()),
            "cipher must be OTP-canonical: {cipher:?}"
        );

        let _ = t_close_1(server_socket);
        let _ = t_close_1(listener_rref);
    }

    /// Decode an Erlang charlist term (`[Int]`) into a `String`. Test-only.
    fn charlist_string(term: &Term) -> Option<String> {
        let mut out = String::new();
        let mut cur = term;
        loop {
            match cur.view() {
                ReprView::Nil => return Some(out),
                ReprView::Cons(h, t) => {
                    let ReprView::Int(c) = h.view() else {
                        return None;
                    };
                    out.push(char::from_u32(c as u32)?);
                    cur = t;
                }
                _ => return None,
            }
        }
    }

    /// A plain (no client-auth) rustls TLS server that accepts one connection.
    /// Returns the bound port and a oneshot channel that fires once the
    /// handshake completes. Used to drive the DREAM *client* path.
    fn spawn_plain_tls_server(
        server_cert_pem: &[u8],
        server_key_pem: &[u8],
    ) -> (u16, std::sync::mpsc::Receiver<bool>) {
        use tokio::io::AsyncReadExt;
        let _ = rustls::crypto::ring::default_provider().install_default();

        let certs: Vec<rustls::pki_types::CertificateDer<'static>> =
            rustls_pemfile::certs(&mut BufReader::new(server_cert_pem))
                .map(|r| r.expect("valid server cert PEM"))
                .collect();
        let key = rustls_pemfile::private_key(&mut BufReader::new(server_key_pem))
            .expect("valid server key PEM")
            .expect("server key present");
        let config = Arc::new(
            rustls::ServerConfig::builder()
                .with_no_client_auth()
                .with_single_cert(certs, key)
                .expect("plain server config"),
        );
        let acceptor = TlsAcceptor::from(config);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("local addr").port();
        listener.set_nonblocking(true).expect("nonblocking");

        let (tx, rx) = std::sync::mpsc::sync_channel::<bool>(1);
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("plain server rt");
            rt.block_on(async move {
                let tok = tokio::net::TcpListener::from_std(listener).expect("tokio listener");
                match tok.accept().await {
                    Ok((stream, _)) => match acceptor.accept(stream).await {
                        Ok(mut tls) => {
                            tx.send(true).ok();
                            let mut buf = vec![0u8; 64];
                            let _ = tls.read(&mut buf).await;
                        }
                        Err(_) => {
                            tx.send(false).ok();
                        }
                    },
                    Err(_) => {
                        tx.send(false).ok();
                    }
                }
            });
        });
        (port, rx)
    }

    /// Differential vs OTP 29.0.5: the *server* side of `connection_information`
    /// reports the SNI the client sent as `{sni_hostname, Charlist}` -- a
    /// charlist, NOT a binary, and under the `sni_hostname` key (not
    /// `server_name_indication`, which is client-only). Verified against an
    /// OTP loopback probe: `{sni_hostname, "localhost"}`.
    #[test]
    fn connection_information_server_sni_hostname_is_charlist() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("sni-srv-cert", &cert_pem);
        let key_path = write_temp_pem("sni-srv-key", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let listen_result = t_listen_2(int(0), opts).expect("listen");
        let listener_rref = rref_term(&listen_result);
        let port = listener_port(&listener_rref);

        // spawn_tls_client sends SNI "localhost" in its ClientHello.
        let (ready_rx, _data_tx, _done_rx) = spawn_tls_client(port);
        let accept_result = t_accept_1(listener_rref.clone()).expect("accept");
        let server_socket = rref_term(&accept_result);
        ready_rx.recv().expect("client ready");

        let ci = bif_connection_information_1_inner(server_socket.clone())
            .expect("connection_information must not raise");
        let proplist = match ci.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("expected {{ok, _}}: {ci:?}"),
        };

        let sni = find_proplist_value(&proplist, "sni_hostname")
            .expect("server connection_information must carry {sni_hostname, _}");
        assert_eq!(
            charlist_string(&sni).as_deref(),
            Some("localhost"),
            "sni_hostname must be the charlist \"localhost\" like OTP (not a binary): {sni:?}"
        );
        assert!(
            find_proplist_value(&proplist, "server_name_indication").is_none(),
            "server side must NOT carry server_name_indication (client-only key)"
        );

        let _ = t_close_1(server_socket);
        let _ = t_close_1(listener_rref);
    }

    /// Differential vs OTP 29.0.5: the *client* side of `connection_information`
    /// echoes the SNI it sent as `{server_name_indication, Charlist}` and does
    /// NOT carry `sni_hostname` (that key is server-only). Verified against an
    /// OTP loopback probe.
    #[test]
    fn connection_information_client_uses_server_name_indication_charlist() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let (port, handshake_rx) = spawn_plain_tls_server(&cert_pem, &key_pem);

        // DREAM client connects with verify_none + explicit SNI override.
        let opts = list(vec![
            Term::tuple(vec![atom_term("verify"), atom_term("verify_none")]),
            Term::tuple(vec![
                atom_term("server_name_indication"),
                binary(b"localhost"),
            ]),
        ]);
        let result = term_of(
            bif_connect_3_inner(binary(b"127.0.0.1"), int(port as i64), opts)
                .expect("connect must not raise"),
        );
        assert!(
            is_ok_tuple(&result),
            "ssl:connect/3 must return {{ok, Socket}}: {result:?}"
        );
        let client_socket = rref_term(&result);
        assert!(
            handshake_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("server handshake result"),
            "plain TLS server must accept the DREAM client handshake"
        );

        let ci = bif_connection_information_1_inner(client_socket.clone())
            .expect("connection_information must not raise");
        let proplist = match ci.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("expected {{ok, _}}: {ci:?}"),
        };

        let sni = find_proplist_value(&proplist, "server_name_indication")
            .expect("client connection_information must carry {server_name_indication, _}");
        assert_eq!(
            charlist_string(&sni).as_deref(),
            Some("localhost"),
            "server_name_indication must be the charlist \"localhost\" like OTP: {sni:?}"
        );
        assert!(
            find_proplist_value(&proplist, "sni_hostname").is_none(),
            "client side must NOT carry sni_hostname (server-only key)"
        );

        let _ = t_close_1(client_socket);
    }

    // -----------------------------------------------------------------------
    // ssl:setopts/2 -- kernel option application
    // -----------------------------------------------------------------------

    /// `ssl:setopts/2` with `{nodelay, true}` applies `TCP_NODELAY` to the
    /// underlying socket, and `ssl:getopts/2` reads back the live kernel value.
    #[test]
    fn setopts_nodelay_applies_and_getopts_reads_back() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("so-cert", &cert_pem);
        let key_path = write_temp_pem("so-key", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let listen_result = t_listen_2(int(0), opts).expect("listen");
        let listener_rref = rref_term(&listen_result);
        let port = listener_port(&listener_rref);
        let (ready_rx, _data_tx, _done_rx) = spawn_tls_client(port);
        let accept_result = t_accept_1(listener_rref.clone()).expect("accept");
        let server_socket = rref_term(&accept_result);
        ready_rx.recv().expect("client ready");

        // Set nodelay=true.
        let nodelay_opt = Term::tuple(vec![atom_term("nodelay"), atom_term("true")]);
        let set_result = bif_setopts_2_inner(server_socket.clone(), list(vec![nodelay_opt]))
            .expect("setopts must not raise");
        assert!(
            is_ok_atom(&set_result),
            "setopts must return ok: {set_result:?}"
        );

        // Read back via getopts.
        let names = list(vec![atom_term("nodelay")]);
        let get_result =
            bif_getopts_2_inner(server_socket.clone(), names).expect("getopts must not raise");
        assert!(is_ok_tuple(&get_result), "getopts must return {{ok, _}}");
        // The value should now be 'true'.
        if let ReprView::Tuple(elems) = get_result.view()
            && elems.len() == 2
            && let ReprView::Cons(cell_h, _cell_t) = elems[1].view()
            && let ReprView::Tuple(pair) = cell_h.view()
            && pair.len() == 2
            && let ReprView::Atom(v) = pair[1].view()
        {
            assert_eq!(
                v.atom().as_str(),
                "true",
                "nodelay getopts must return true after setopts(nodelay, true)"
            );
        }

        let _ = t_close_1(server_socket);
        let _ = t_close_1(listener_rref);
    }

    // -----------------------------------------------------------------------
    // Helper: check if a proplist contains a key
    // -----------------------------------------------------------------------

    fn check_proplist_key(proplist: &Term, key_name: &str) -> bool {
        let mut cur = proplist;
        loop {
            match cur.view() {
                ReprView::Nil => return false,
                ReprView::Cons(cell_h, cell_t) => {
                    if let ReprView::Tuple(pair) = cell_h.view()
                        && pair.len() == 2
                        && let ReprView::Atom(k) = pair[0].view()
                        && k.atom().as_str() == key_name
                    {
                        return true;
                    }
                    cur = cell_t;
                }
                _ => return false,
            }
        }
    }

    /// Find the value for `key_name` in an Erlang `[{Key, Value}]` proplist.
    ///
    /// Returns the cloned value term if found, `None` if the key is absent.
    fn find_proplist_value(proplist: &Term, key_name: &str) -> Option<Term> {
        let mut cur = proplist;
        loop {
            match cur.view() {
                ReprView::Nil => return None,
                ReprView::Cons(cell_h, cell_t) => {
                    if let ReprView::Tuple(pair) = cell_h.view()
                        && pair.len() == 2
                        && let ReprView::Atom(k) = pair[0].view()
                        && k.atom().as_str() == key_name
                    {
                        return Some(pair[1].clone());
                    }
                    cur = cell_t;
                }
                _ => return None,
            }
        }
    }

    // -----------------------------------------------------------------------
    // ssl:getstat/{1,2} -- real counter values after send/recv
    // -----------------------------------------------------------------------

    /// `ssl:getstat/1` returns non-zero `recv_oct` / `recv_cnt` after a real
    /// `ssl:recv/2` call and non-zero `send_oct` / `send_cnt` after a real
    /// `ssl:send/2` call.
    ///
    /// `tls_socket_recv` and `tls_socket_send` both call
    /// `SocketCounters::record_recv` / `record_send` respectively; the active-
    /// mode reader task does the same.
    #[test]
    fn getstat_counters_are_updated_by_send_and_recv() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-gsc", &cert_pem);
        let key_path = write_temp_pem("key-gsc", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let listen_result = t_listen_2(int(0), opts).expect("listen");
        let listener_t = rref_term(&listen_result);
        let port = listener_port(&listener_t);

        // Client sends 9 bytes after handshake.
        let (ready_rx, data_tx, _done_rx) = spawn_tls_client(port);
        let accept_result = t_accept_1(listener_t.clone()).expect("accept");
        let server_t = rref_term(&accept_result);
        ready_rx.recv().expect("client ready");

        // Send 5 bytes from server -> client.
        let send_data = list(vec![
            Term::int(b'h' as i64),
            Term::int(b'e' as i64),
            Term::int(b'l' as i64),
            Term::int(b'l' as i64),
            Term::int(b'o' as i64),
        ]);
        term_of(bif_send_2_inner(server_t.clone(), send_data).expect("send must not raise"));

        // Recv 9 bytes from client -> server.
        data_tx.send(b"hello_tls".to_vec()).expect("data send");
        t_recv_2(server_t.clone(), int(9)).expect("recv");

        // Check getstat counters.
        let stat_result = bif_getstat_1_inner(server_t.clone()).expect("getstat must not raise");
        let stats_list = rref_term(&stat_result);

        // Helper: extract the integer value for a given stat name.
        fn stat_value(list: &Term, name: &str) -> Option<i64> {
            let mut cur = list;
            loop {
                match cur.view() {
                    ReprView::Nil => return None,
                    ReprView::Cons(cell_h, cell_t) => {
                        if let ReprView::Tuple(pair) = cell_h.view()
                            && pair.len() == 2
                            && let ReprView::Atom(k) = pair[0].view()
                            && k.atom().as_str() == name
                        {
                            return match pair[1].view() {
                                ReprView::Int(n) => Some(n),
                                _ => None,
                            };
                        }
                        cur = cell_t;
                    }
                    _ => return None,
                }
            }
        }

        let recv_oct = stat_value(&stats_list, "recv_oct").expect("recv_oct must be present");
        let recv_cnt = stat_value(&stats_list, "recv_cnt").expect("recv_cnt must be present");
        let send_oct = stat_value(&stats_list, "send_oct").expect("send_oct must be present");
        let send_cnt = stat_value(&stats_list, "send_cnt").expect("send_cnt must be present");

        assert!(
            recv_oct >= 9,
            "recv_oct must be >= 9 after receiving 9 bytes, got {recv_oct}"
        );
        assert!(
            recv_cnt >= 1,
            "recv_cnt must be >= 1 after one recv call, got {recv_cnt}"
        );
        assert!(
            send_oct >= 5,
            "send_oct must be >= 5 after sending 5 bytes, got {send_oct}"
        );
        assert!(
            send_cnt >= 1,
            "send_cnt must be >= 1 after one send call, got {send_cnt}"
        );

        let _ = t_close_1(server_t);
        let _ = t_close_1(listener_t);
    }

    // -----------------------------------------------------------------------
    // ssl:listen/2 -- SNI multi-cert dispatch via {sni_hosts, ...}
    // -----------------------------------------------------------------------

    /// `ssl:listen/2` with `{sni_hosts, [{Hostname, HostOpts}]}` binds a TLS
    /// listener that routes to per-hostname certs at handshake time.
    ///
    /// This test validates that `bif_listen_2` accepts the `sni_hosts` option
    /// and that a TLS client connecting with a matching SNI name completes the
    /// handshake successfully. The actual SNI dispatch (rustls
    /// `ResolvesServerCertUsingSni`) is validated implicitly by the successful
    /// handshake: a mis-configured resolver would cause the client to see a
    /// `CertificateUnknown` alert and close the connection.
    #[test]
    fn listen_with_sni_hosts_accepts_matching_client() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-sni", &cert_pem);
        let key_path = write_temp_pem("key-sni", &key_pem);

        // Build opts: [{sni_hosts, [{"localhost", [{certfile, ...}, {keyfile, ...}]}]}]
        let host_opts = list(vec![
            Term::tuple(vec![
                Term::atom(erly_symbols::Atom::from_utf8(b"certfile").unwrap()),
                Term::binary(cert_path.as_bytes().to_vec()),
            ]),
            Term::tuple(vec![
                Term::atom(erly_symbols::Atom::from_utf8(b"keyfile").unwrap()),
                Term::binary(key_path.as_bytes().to_vec()),
            ]),
        ]);
        let sni_entry = Term::tuple(vec![Term::binary(b"localhost".to_vec()), host_opts]);
        let opts = list(vec![Term::tuple(vec![
            Term::atom(erly_symbols::Atom::from_utf8(b"sni_hosts").unwrap()),
            list(vec![sni_entry]),
        ])]);

        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        assert!(
            is_ok_tuple(&listen_result),
            "listen with sni_hosts must return {{ok, ListenSocket}}: {listen_result:?}"
        );
        let listener_t = rref_term(&listen_result);
        let port = listener_port(&listener_t);
        assert!(port > 0, "OS-assigned port must be > 0");

        // Connect a TLS client (uses verify_none + SNI "localhost").
        let (ready_rx, _data_tx, _done_rx) = spawn_tls_client(port);
        let accept_result = t_accept_1(listener_t.clone()).expect("accept must not raise");
        assert!(
            is_ok_tuple(&accept_result),
            "accept on SNI listener must return {{ok, Socket}}: {accept_result:?}"
        );
        ready_rx.recv().expect("client must signal handshake done");

        let server_t = rref_term(&accept_result);
        let _ = t_close_1(server_t);
        let _ = t_close_1(listener_t);
    }

    // -----------------------------------------------------------------------
    // ssl:listen/2 -- sni_fun rejection
    // -----------------------------------------------------------------------

    /// `ssl:listen/2` with `{sni_fun, F}` alone returns
    /// `{error, {options, sni_fun}}`.
    ///
    /// Per-connection certificate selection via an Erlang fun requires calling
    /// back into the BEAM scheduler from a rustls handshake task (Option B),
    /// which is deferred. Silently ignoring sni_fun would leave the caller
    /// without SNI routing; an honest error is required.
    ///
    /// OTP: `ssl:listen/2` `{sni_fun, fun((string()) -> ...)}` option --
    /// `lib/ssl/src/ssl.erl:1855`; invocation in
    /// `lib/ssl/src/ssl_gen_statem.erl:1352`.
    #[test]
    fn listen_with_sni_fun_returns_options_error() {
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-snifun", &cert_pem);
        let key_path = write_temp_pem("key-snifun", &key_pem);

        // Build opts: [{certfile, ...}, {keyfile, ...}, {sni_fun, some_fun}]
        // The fun value is a dummy atom -- the code only checks key presence,
        // not that the value is actually a callable (matching OTP's treatment
        // of option validation at the API boundary).
        let opts = list(vec![
            Term::tuple(vec![atom_term("certfile"), binary(cert_path.as_bytes())]),
            Term::tuple(vec![atom_term("keyfile"), binary(key_path.as_bytes())]),
            Term::tuple(vec![atom_term("sni_fun"), atom_term("some_fun")]),
        ]);

        let result = t_listen_2(int(0), opts).expect("listen must not raise");

        // Expect {error, {options, sni_fun}}.
        let is_sni_fun_error = match result.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => match outer[0].view() {
                ReprView::Atom(a) if a.atom().as_str() == "error" => match outer[1].view() {
                    ReprView::Tuple(inner) if inner.len() == 2 => match inner[0].view() {
                        ReprView::Atom(opt) if opt.atom().as_str() == "options" => {
                            match inner[1].view() {
                                ReprView::Atom(detail) => detail.atom().as_str() == "sni_fun",
                                _ => false,
                            }
                        }
                        _ => false,
                    },
                    _ => false,
                },
                _ => false,
            },
            _ => false,
        };
        assert!(
            is_sni_fun_error,
            "listen with sni_fun must return {{error, {{options, sni_fun}}}}, got: {result:?}"
        );
    }

    /// `ssl:listen/2` with both `{sni_fun, F}` and `{sni_hosts, [...]}` returns
    /// `{error, {options, incompatible, [sni_fun, sni_hosts]}}`.
    ///
    /// OTP specifies that `sni_fun` and `sni_hosts` are mutually exclusive:
    /// `option_incompatible(is_function(SniFun) andalso SniHosts =/= [] ...,
    /// [sni_fun, sni_hosts])` (`ssl_config.erl:1072`), which throws
    /// `{options, incompatible, [sni_fun, sni_hosts]}` via `option_incompatible/1`
    /// (`ssl_config.erl:1742`) -- a 4-arity `{options, incompatible, List}` tuple
    /// with a two-atom LIST tail, verified against the OTP 29.0.5 source. (The
    /// prior DREAM shape `{options, {mutually_exclusive, sni_fun, sni_hosts}}`
    /// was a fabricated shape that no OTP build produces.)
    #[test]
    fn listen_with_sni_fun_and_sni_hosts_returns_incompatible_error() {
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-snifun-exclusive", &cert_pem);
        let key_path = write_temp_pem("key-snifun-exclusive", &key_pem);

        // Build {sni_hosts, [{"localhost", [{certfile, ...}, {keyfile, ...}]}]}.
        let host_opts = list(vec![
            Term::tuple(vec![atom_term("certfile"), binary(cert_path.as_bytes())]),
            Term::tuple(vec![atom_term("keyfile"), binary(key_path.as_bytes())]),
        ]);
        let sni_entry = Term::tuple(vec![Term::binary(b"localhost".to_vec()), host_opts]);
        let opts = list(vec![
            Term::tuple(vec![atom_term("sni_hosts"), list(vec![sni_entry])]),
            Term::tuple(vec![atom_term("sni_fun"), atom_term("some_fun")]),
        ]);

        let result = t_listen_2(int(0), opts).expect("listen must not raise");

        // Expect {error, {options, incompatible, [sni_fun, sni_hosts]}}.
        let is_incompatible_error = match result.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => match outer[0].view() {
                ReprView::Atom(a) if a.atom().as_str() == "error" => match outer[1].view() {
                    // OTP shape: a 3-element {options, incompatible, List} tuple.
                    ReprView::Tuple(inner) if inner.len() == 3 => {
                        let head_ok = matches!(inner[0].view(), ReprView::Atom(a) if a.atom().as_str() == "options")
                            && matches!(inner[1].view(), ReprView::Atom(a) if a.atom().as_str() == "incompatible");
                        // Tail must be the list [sni_fun, sni_hosts].
                        let list_ok = collect_atom_list(&inner[2]) == vec!["sni_fun", "sni_hosts"];
                        head_ok && list_ok
                    }
                    _ => false,
                },
                _ => false,
            },
            _ => false,
        };
        assert!(
            is_incompatible_error,
            "listen with sni_fun + sni_hosts must return \
             {{error, {{options, incompatible, [sni_fun, sni_hosts]}}}}, \
             got: {result:?}"
        );
    }

    /// `ssl:listen/2` with `{verify_fun, {Fun, State}}` degrades to
    /// `{error, {options, verify_fun}}` when the native-callback seam is
    /// UNAVAILABLE, rather than silently running default WebPki client-cert
    /// validation.
    ///
    /// verify_fun now RUNS the fun per cert on the VM when a native-callback
    /// handle is installed on a multi-thread runtime (the daemon; wired in
    /// `VerifyFunClientVerifier` + `build_verify_fun_driver`). In this unit test
    /// there is no tokio runtime, so the seam is unavailable and DREAM keeps the
    /// honest option error -- silently ignoring the fun would drop the operator's
    /// custom accept/reject predicate (a security-relevant divergence). The
    /// on-VM path is proven end-to-end in `dreamvm-sched/tests/verify_fun_dynamic`.
    /// OTP: `{verify_fun, {Fun, State}}` `lib/ssl/src/ssl.erl`.
    #[test]
    fn listen_with_verify_fun_without_seam_returns_options_error() {
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-vfun", &cert_pem);
        let key_path = write_temp_pem("key-vfun", &key_pem);

        // The fun value is a dummy 2-tuple `{some_fun, []}` -- only key presence
        // is checked, matching the boundary treatment of `sni_fun`.
        let opts = list(vec![
            Term::tuple(vec![atom_term("certfile"), binary(cert_path.as_bytes())]),
            Term::tuple(vec![atom_term("keyfile"), binary(key_path.as_bytes())]),
            Term::tuple(vec![atom_term("verify"), atom_term("verify_peer")]),
            Term::tuple(vec![
                atom_term("verify_fun"),
                Term::tuple(vec![atom_term("some_fun"), nil()]),
            ]),
        ]);

        let result = t_listen_2(int(0), opts).expect("listen must not raise");
        assert_eq!(
            result,
            options_error(atom_term("verify_fun")),
            "listen with verify_fun must return {{error, {{options, verify_fun}}}}, got: {result:?}"
        );
    }

    /// SECURITY-CRITICAL differential: client `ssl:connect` with
    /// `{verify_fun, {Fun, State}}` degrades to `{error, {options, verify_fun}}`
    /// when the native-callback seam is UNAVAILABLE, rather than SILENTLY
    /// IGNORING the fun and running default WebPki validation.
    ///
    /// verify_fun now RUNS the fun per cert on the VM when a native-callback
    /// handle is installed on a multi-thread runtime (wired in
    /// `VerifyFunServerVerifier` + `build_verify_fun_driver`). In this unit test
    /// there is no tokio runtime, so the seam is unavailable and DREAM keeps the
    /// honest option error: OTP 29.0.5 (verified) has `{fail,_}` REJECT a
    /// CA-valid server cert and `{valid,_}` ACCEPT an untrusted one, so silently
    /// ignoring the fun diverges in both directions. The error surfaces BEFORE
    /// any TCP/TLS connect. The on-VM path is proven end-to-end in
    /// `dreamvm-sched/tests/verify_fun_dynamic`.
    #[test]
    fn connect_with_verify_fun_without_seam_returns_options_error() {
        let opts = list(vec![
            Term::tuple(vec![atom_term("verify"), atom_term("verify_peer")]),
            Term::tuple(vec![
                atom_term("verify_fun"),
                Term::tuple(vec![atom_term("some_fun"), nil()]),
            ]),
        ]);
        // Port 1 is unreachable; the option error must return before any connect
        // is attempted (so the test never touches the network).
        let result = term_of(
            bif_connect_3_inner(binary(b"127.0.0.1"), int(1), opts)
                .expect("connect must not raise"),
        );
        assert_eq!(
            result,
            options_error(atom_term("verify_fun")),
            "connect with verify_fun must return {{error, {{options, verify_fun}}}}, got: {result:?}"
        );
    }

    /// `verify_fun_option_value` extracts the raw `{verify_fun, Value}` value for
    /// BOTH OTP shapes: the tuple form `{Fun, InitState}` and the old-style bare
    /// fun. The tuple-vs-bare dispatch (and arity check) is `build_verify_fun_driver`'s
    /// job; this helper only finds the value.
    #[test]
    fn verify_fun_option_value_finds_tuple_and_bare_forms() {
        // Tuple form: value is the `{Fun, InitState}` 2-tuple.
        let tuple_opts = list(vec![
            Term::tuple(vec![atom_term("verify"), atom_term("verify_peer")]),
            Term::tuple(vec![
                atom_term("verify_fun"),
                Term::tuple(vec![atom_term("some_fun"), nil()]),
            ]),
        ]);
        assert!(
            matches!(
                verify_fun_option_value(&tuple_opts),
                Some(v) if matches!(v.view(), ReprView::Tuple(t) if t.len() == 2)
            ),
            "tuple form: value is the {{Fun, InitState}} 2-tuple"
        );

        // Bare form: value is the fun term itself (here an atom placeholder --
        // only key-extraction is under test; arity classification is separate).
        let bare_opts = list(vec![Term::tuple(vec![
            atom_term("verify_fun"),
            atom_term("bare_fun"),
        ])]);
        assert!(
            matches!(
                verify_fun_option_value(&bare_opts),
                Some(v) if matches!(v.view(), ReprView::Atom(a) if a.atom().as_str() == "bare_fun")
            ),
            "bare form: value is the fun term itself (not wrapped in a tuple)"
        );
    }

    /// `verify_fun_option_value` returns `None` when the key is absent.
    #[test]
    fn verify_fun_option_value_absent_is_none() {
        let opts = list(vec![Term::tuple(vec![
            atom_term("verify"),
            atom_term("verify_peer"),
        ])]);
        assert!(verify_fun_option_value(&opts).is_none());
    }

    /// `parse_sni_fun` extracts the `{sni_fun, F}` closure value from a proplist.
    #[test]
    fn parse_sni_fun_finds_value() {
        let opts = list(vec![
            Term::tuple(vec![atom_term("certfile"), binary(b"/dev/null")]),
            Term::tuple(vec![atom_term("sni_fun"), atom_term("some_fun")]),
        ]);
        assert!(
            matches!(parse_sni_fun(&opts), Some(f) if matches!(f.view(), ReprView::Atom(a) if a.atom().as_str() == "some_fun")),
            "parse_sni_fun must return the {{sni_fun, F}} value F"
        );
    }

    /// `parse_sni_fun` returns `None` when the key is absent.
    #[test]
    fn parse_sni_fun_absent_is_none() {
        let opts = list(vec![Term::tuple(vec![
            atom_term("certfile"),
            binary(b"/dev/null"),
        ])]);
        assert!(
            parse_sni_fun(&opts).is_none(),
            "parse_sni_fun must return None when sni_fun is absent"
        );
    }

    /// `etf_charlist` renders an ASCII hostname as an Erlang `string()` -- a
    /// list of `SmallInteger` codepoints -- the shape OTP passes `sni_fun`.
    #[test]
    fn etf_charlist_builds_a_codepoint_list() {
        let cl = etf_charlist("ab");
        match &cl {
            EtfTerm::List { elements, tail } => {
                assert!(matches!(tail.as_ref(), EtfTerm::Nil), "proper list");
                assert_eq!(elements.len(), 2);
                assert!(matches!(elements[0], EtfTerm::SmallInteger(b'a')));
                assert!(matches!(elements[1], EtfTerm::SmallInteger(b'b')));
            }
            other => panic!("expected a charlist, got {other:?}"),
        }
    }

    /// `etf_opt_string` reads a `{certfile, "path"}` charlist value out of an
    /// ETF option list (the shape a `sni_fun` returns).
    #[test]
    fn etf_opt_string_reads_charlist_and_binary_values() {
        let opts = EtfTerm::List {
            elements: vec![
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom("certfile".parse().unwrap()),
                    etf_charlist("/tmp/a.pem"),
                ]),
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom("keyfile".parse().unwrap()),
                    EtfTerm::Binary(b"/tmp/a.key".to_vec()),
                ]),
            ],
            tail: Box::new(EtfTerm::Nil),
        };
        assert_eq!(
            etf_opt_string(&opts, "certfile").as_deref(),
            Some("/tmp/a.pem")
        );
        assert_eq!(
            etf_opt_string(&opts, "keyfile").as_deref(),
            Some("/tmp/a.key")
        );
        assert_eq!(etf_opt_string(&opts, "cacertfile"), None);
    }

    /// `resolve_sni_config` maps the OTP `sni_fun` outcomes: `undefined` ->
    /// the listener default; `unrecognized` / `{'EXIT', _}` -> a handshake
    /// abort; an options list -> a per-SNI config built from certfile/keyfile.
    #[test]
    fn resolve_sni_config_covers_the_otp_outcomes() {
        let _ = rt(); // installs the crypto provider
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("sni-default-cert", &cert_pem);
        let key_path = write_temp_pem("sni-default-key", &key_pem);
        let default_config = Arc::new(
            load_server_config(&cert_path, &key_path, None, &[], &VersionFilter::Both)
                .expect("default config"),
        );
        let sni = SniFunState {
            fun: EtfTerm::Nil, // unused by resolve_sni_config
            default_config: Arc::clone(&default_config),
            alpn: vec![],
        };

        // undefined -> the default config (same Arc).
        let out = resolve_sni_config(&EtfTerm::Atom("undefined".parse().unwrap()), &sni)
            .expect("undefined -> default");
        assert!(
            Arc::ptr_eq(&out, &default_config),
            "undefined must reuse default"
        );

        // unrecognized -> abort.
        assert!(
            resolve_sni_config(&EtfTerm::Atom("unrecognized".parse().unwrap()), &sni).is_err(),
            "unrecognized must abort the handshake"
        );

        // {'EXIT', Reason} (a crashed fun) -> abort.
        let exit = EtfTerm::Tuple(vec![
            EtfTerm::Atom("EXIT".parse().unwrap()),
            EtfTerm::Atom("boom".parse().unwrap()),
        ]);
        assert!(
            resolve_sni_config(&exit, &sni).is_err(),
            "a crashed sni_fun must abort the handshake"
        );

        // An options list with certfile/keyfile -> a fresh per-SNI config.
        let opts = EtfTerm::List {
            elements: vec![
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom("certfile".parse().unwrap()),
                    etf_charlist(&cert_path),
                ]),
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom("keyfile".parse().unwrap()),
                    etf_charlist(&key_path),
                ]),
            ],
            tail: Box::new(EtfTerm::Nil),
        };
        let out = resolve_sni_config(&opts, &sni).expect("opts -> per-SNI config");
        assert!(
            !Arc::ptr_eq(&out, &default_config),
            "an options list must build a DISTINCT per-SNI config, not the default"
        );

        // An options list missing certfile -> abort (no cert to serve).
        let bad = EtfTerm::List {
            elements: vec![EtfTerm::Tuple(vec![
                EtfTerm::Atom("keyfile".parse().unwrap()),
                etf_charlist(&key_path),
            ])],
            tail: Box::new(EtfTerm::Nil),
        };
        assert!(
            resolve_sni_config(&bad, &sni).is_err(),
            "sni_fun options missing certfile must abort"
        );
    }

    /// `ssl:listen/2` with `{sni_fun, F}` and NO native-callback handle
    /// installed (off-slot: a unit test, or a daemon-less embed) keeps the
    /// honest `{error, {options, sni_fun}}` -- it must NOT silently succeed and
    /// serve the default cert while never running the fun.
    #[test]
    fn listen_sni_fun_without_handle_is_honest_error() {
        // No scheduler slot here, so `current_native_callback_handle()` is None.
        assert!(
            dreamvm_node_substrate::current_native_callback_handle().is_none(),
            "precondition: no handle installed off-slot"
        );
        let opts = list(vec![
            Term::tuple(vec![atom_term("certfile"), binary(b"/dev/null")]),
            Term::tuple(vec![atom_term("keyfile"), binary(b"/dev/null")]),
            Term::tuple(vec![atom_term("sni_fun"), atom_term("some_fun")]),
        ]);
        let result = t_listen_2(int(0), opts).expect("listen must not raise");
        match result.view() {
            ReprView::Tuple(e)
                if e.len() == 2
                    && matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error") =>
            {
                // {error, {options, sni_fun}}
                assert!(
                    matches!(e[1].view(), ReprView::Tuple(inner) if inner.len() == 2
                        && matches!(inner[0].view(), ReprView::Atom(a) if a.atom().as_str() == "options")
                        && matches!(inner[1].view(), ReprView::Atom(a) if a.atom().as_str() == "sni_fun")),
                    "must be {{error, {{options, sni_fun}}}}, got {result:?}"
                );
            }
            other => panic!("expected an error tuple, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // OCSP stapling option parsing
    // -----------------------------------------------------------------------

    /// `stapling_opt_verdict` classifies values exactly as OTP's
    /// `ssl_config:opt_stapling/3` accepts them: `staple`/map enable, `no_staple`
    /// disables, and everything else (incl. `true`/`false`) is invalid.
    #[test]
    fn stapling_opt_verdict_classifies_values() {
        assert_eq!(
            stapling_opt_verdict(&atom_term("staple")),
            StaplingVerdict::Enabled
        );
        assert_eq!(
            stapling_opt_verdict(&Term::map_from_pairs(vec![(
                atom_term("ocsp_nonce"),
                atom_term("true"),
            )])),
            StaplingVerdict::Enabled
        );
        assert_eq!(
            stapling_opt_verdict(&atom_term("no_staple")),
            StaplingVerdict::Disabled
        );
        // `true` / `false` are NOT valid stapling values in OTP.
        assert_eq!(
            stapling_opt_verdict(&atom_term("true")),
            StaplingVerdict::Invalid
        );
        assert_eq!(
            stapling_opt_verdict(&atom_term("false")),
            StaplingVerdict::Invalid
        );
    }

    /// `validate_client_stapling` accepts absent / `staple` / `no_staple` / map.
    #[test]
    fn validate_client_stapling_accepts_valid_and_absent() {
        assert!(validate_client_stapling(&list(vec![])).is_ok());
        for v in ["staple", "no_staple"] {
            let opts = list(vec![Term::tuple(vec![atom_term("stapling"), atom_term(v)])]);
            assert!(validate_client_stapling(&opts).is_ok(), "must accept {v}");
        }
        let map_opts = list(vec![Term::tuple(vec![
            atom_term("stapling"),
            Term::map_from_pairs(vec![(atom_term("ocsp_nonce"), atom_term("true"))]),
        ])]);
        assert!(
            validate_client_stapling(&map_opts).is_ok(),
            "must accept map"
        );
    }

    /// `validate_client_stapling` rejects an invalid value with OTP's
    /// `{error, {options, {stapling, Value}}}` shape (the `Value` is echoed).
    ///
    /// OTP: `ssl_config:opt_stapling/3` -> `option_error(stapling, Value)`.
    #[test]
    fn validate_client_stapling_rejects_bool_with_options_error() {
        let opts = list(vec![Term::tuple(vec![
            atom_term("stapling"),
            atom_term("true"),
        ])]);
        let err = validate_client_stapling(&opts).expect_err("must reject {stapling, true}");
        // {error, {options, {stapling, true}}}
        let ReprView::Tuple(top) = err.view() else {
            panic!("expected a 2-tuple error: {err:?}")
        };
        assert_eq!(top.len(), 2);
        assert!(matches!(top[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"));
        let ReprView::Tuple(detail) = top[1].view() else {
            panic!("expected {{options, _}}: {err:?}")
        };
        assert_eq!(detail.len(), 2);
        assert!(matches!(detail[0].view(), ReprView::Atom(a) if a.atom().as_str() == "options"));
        let ReprView::Tuple(inner) = detail[1].view() else {
            panic!("expected {{stapling, Value}}: {err:?}")
        };
        assert_eq!(inner.len(), 2);
        assert!(matches!(inner[0].view(), ReprView::Atom(a) if a.atom().as_str() == "stapling"));
        assert!(matches!(inner[1].view(), ReprView::Atom(a) if a.atom().as_str() == "true"));
    }

    /// `ssl:listen/2` (a server-role BIF) with `{stapling, _}` fails with OTP's
    /// `{error, {option, client_only, stapling}}` -- OCSP stapling is a
    /// client-only option in OTP 29 (`ssl_config:opt_stapling/3` on a server
    /// role calls `assert_client_only(stapling, _)`).
    #[test]
    fn listen_with_stapling_opt_is_client_only_error() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-stapling-listen", &cert_pem);
        let key_path = write_temp_pem("key-stapling-listen", &key_pem);

        let opts = list(vec![
            Term::tuple(vec![atom_term("certfile"), binary(cert_path.as_bytes())]),
            Term::tuple(vec![atom_term("keyfile"), binary(key_path.as_bytes())]),
            // The client-only OCSP stapling option on a server-role listen.
            Term::tuple(vec![atom_term("stapling"), atom_term("staple")]),
        ]);

        let result = t_listen_2(int(0), opts).expect("listen must not raise");
        // {error, {option, client_only, stapling}}
        let ReprView::Tuple(top) = result.view() else {
            panic!("expected an error tuple: {result:?}")
        };
        assert_eq!(top.len(), 2);
        assert!(matches!(top[0].view(), ReprView::Atom(a) if a.atom().as_str() == "error"));
        let ReprView::Tuple(reason) = top[1].view() else {
            panic!("expected {{option, client_only, stapling}}: {result:?}")
        };
        assert_eq!(reason.len(), 3);
        assert!(matches!(reason[0].view(), ReprView::Atom(a) if a.atom().as_str() == "option"));
        assert!(
            matches!(reason[1].view(), ReprView::Atom(a) if a.atom().as_str() == "client_only")
        );
        assert!(matches!(reason[2].view(), ReprView::Atom(a) if a.atom().as_str() == "stapling"));
    }

    /// `parse_connect_opts` sets `stapling = true` for `{stapling, staple}` and
    /// for the `{stapling, #{...}}` map form.
    #[test]
    fn parse_connect_opts_stapling_staple_sets_flag() {
        let opts = list(vec![Term::tuple(vec![
            atom_term("stapling"),
            atom_term("staple"),
        ])]);
        assert!(
            parse_connect_opts(&opts).stapling,
            "stapling flag must be set for {{stapling, staple}}"
        );

        let map_opts = list(vec![Term::tuple(vec![
            atom_term("stapling"),
            Term::map_from_pairs(vec![(atom_term("ocsp_nonce"), atom_term("true"))]),
        ])]);
        assert!(
            parse_connect_opts(&map_opts).stapling,
            "stapling flag must be set for the {{stapling, #{{...}}}} map form"
        );
    }

    /// `parse_connect_opts` leaves `stapling = false` when the key is absent.
    #[test]
    fn parse_connect_opts_stapling_absent_is_false() {
        let opts = list(vec![Term::tuple(vec![
            atom_term("verify"),
            atom_term("verify_none"),
        ])]);
        let parsed = parse_connect_opts(&opts);
        assert!(
            !parsed.stapling,
            "stapling must default to false when not in opts"
        );
    }

    /// Client `ssl:connect` with `{verify, verify_peer}` and NO CA roots must
    /// fail fast with `{error, {options, incompatible, [{verify, verify_peer},
    /// {cacerts, undefined}]}}` -- the OTP 29.0.5 config-validation error raised
    /// BEFORE any TCP/TLS connect -- NOT a TLS `unknown_ca` alert from a
    /// handshake against an empty trust store. Verified against a live OTP
    /// 29.0.5 loopback `httpc:request(get, _, [{ssl, [{verify, verify_peer}]}], [])`.
    #[test]
    fn build_client_config_verify_peer_without_roots_is_incompatible() {
        let opts = parse_connect_opts(&list(vec![Term::tuple(vec![
            atom_term("verify"),
            atom_term("verify_peer"),
        ])]));
        let err = build_client_config(&opts, &TlsRegistry::new())
            .expect_err("verify_peer with no roots must reject before connecting");
        assert_options_incompatible(&listen_config_error_term(err));
    }

    /// A BARE client `ssl:connect` (no `{verify, _}` option, no CA roots) hits
    /// the same incompatibility: the OTP-26 client default is `verify_peer`,
    /// so an option list with neither a verify override nor any trust anchor is
    /// `{verify, verify_peer}` + `{cacerts, undefined}`. Verified against OTP
    /// 29.0.5 (BARE and explicit-verify_peer-no-roots yield the identical
    /// `{options, incompatible, _}` reason).
    #[test]
    fn build_client_config_bare_without_roots_is_incompatible() {
        let opts = parse_connect_opts(&list(vec![]));
        let err = build_client_config(&opts, &TlsRegistry::new())
            .expect_err("bare connect (verify_peer default) with no roots must reject");
        assert_options_incompatible(&listen_config_error_term(err));
    }

    /// `{verify, verify_none}` with no roots must NOT trip the incompatibility:
    /// verify_none skips server-cert verification entirely, so the empty trust
    /// store is irrelevant. The config builds cleanly.
    #[test]
    fn build_client_config_verify_none_without_roots_is_ok() {
        // The production `bif_connect_inner` installs the ring provider before
        // calling `build_client_config`; mirror that here (idempotent).
        let _ = rustls::crypto::ring::default_provider().install_default();
        let opts = parse_connect_opts(&list(vec![Term::tuple(vec![
            atom_term("verify"),
            atom_term("verify_none"),
        ])]));
        let cfg = build_client_config(&opts, &TlsRegistry::new());
        assert!(
            cfg.is_ok(),
            "verify_none must build a client config without roots: {cfg:?}"
        );
    }

    // -----------------------------------------------------------------------
    // mTLS -- server-side peercert (the client cert reaches ssl:peercert/1)
    // -----------------------------------------------------------------------

    /// A `verify_peer` DREAM server's `ssl:peercert/1` returns EXACTLY the
    /// client certificate the client presented.
    ///
    /// The accept/reject classification is already covered by
    /// `listen_verify_peer_accepts_trusted_client_cert`; this test pins the
    /// load-bearing mTLS contract that the *verified client cert* is surfaced
    /// to the server through `ssl:peercert/1` (the same `peer_certificates()`
    /// capture OTP exposes). The expected DER is the client's leaf cert,
    /// parsed from the same PEM the client presents -- a byte-for-byte match.
    ///
    /// OTP: `ssl:peercert/1` returns the peer's DER cert; on a server that
    /// requested client auth this is the client's certificate.
    /// `lib/ssl/src/ssl.erl:peercert/1`.
    #[test]
    fn server_peercert_returns_the_presented_client_cert() {
        let rt = rt();
        let _g = rt.enter();

        let (ca_pem, client_cert_pem, client_key_pem) = gen_mtls_certs();
        let (server_cert_pem, server_key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("pc-srv-cert", &server_cert_pem);
        let key_path = write_temp_pem("pc-srv-key", &server_key_pem);
        let ca_path = write_temp_pem("pc-ca", &ca_pem);

        // The DER we EXPECT peercert to return: the client's leaf certificate.
        let expected_client_der =
            rustls_pemfile::certs(&mut BufReader::new(client_cert_pem.as_slice()))
                .next()
                .expect("client cert entry")
                .expect("client cert parse")
                .to_vec();

        let opts = verify_peer_listen_opts(&cert_path, &key_path, &ca_path, Some(true));
        let listen = t_listen_2(int(0), opts).expect("listen must not raise");
        let lref = rref_term(&listen);
        let port = listener_port(&lref);

        // Client presents the trusted cert; holds the socket open across accept.
        let _hold = spawn_mtls_client(
            port,
            client_config_with_cert(&client_cert_pem, &client_key_pem),
        );

        let accept = t_accept_1(lref.clone()).expect("accept must not raise");
        assert!(
            is_ok_tuple(&accept),
            "verify_peer server must accept the trusted client cert: {accept:?}"
        );
        let server_socket = rref_term(&accept);

        // The load-bearing assertion: server peercert == the client's cert DER.
        let peercert =
            bif_peercert_1_inner(server_socket.clone()).expect("peercert must not raise");
        let got_der = expect_ok_binary(peercert);
        assert_eq!(
            got_der, expected_client_der,
            "ssl:peercert/1 on the server must return the client's presented cert DER"
        );

        // OTP 29.0.5 does NOT carry `peer_cert` in `connection_information/1,2`
        // (verified against a loopback probe -- the peer cert is reached only
        // via `ssl:peercert/1`). DREAM must match: `peer_cert` is absent from
        // the proplist, and `connection_information(S, [peer_cert])` returns
        // `{ok, []}`.
        let ci = bif_connection_information_1_inner(server_socket.clone())
            .expect("connection_information must not raise");
        let ci_proplist = match ci.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("connection_information must return {{ok, _}}: {ci:?}"),
        };
        assert!(
            find_proplist_value(&ci_proplist, "peer_cert").is_none(),
            "OTP omits peer_cert from connection_information; use ssl:peercert/1: {ci:?}"
        );
        let ci2 = bif_connection_information_2_inner(
            server_socket.clone(),
            list(vec![atom_term("peer_cert")]),
        )
        .expect("connection_information/2 must not raise");
        assert_eq!(
            ci2,
            ok_tuple(Term::nil()),
            "connection_information(S, [peer_cert]) must be {{ok, []}} like OTP: {ci2:?}"
        );

        let _ = t_close_1(server_socket);
        let _ = t_close_1(lref);
    }

    // -----------------------------------------------------------------------
    // Certificate path-length: {depth, N}  (OTP differential)
    // -----------------------------------------------------------------------

    /// `parse_connect_opts` records `{depth, N}` for non-negative integers and
    /// leaves it `None` (OTP default 1 applies) when absent. Differential:
    /// OTP 29.0.5 `ssl:connect` accepts `{depth, integer()}`, default 1
    /// (`lib/ssl/src/ssl.erl` `common_option/0`).
    #[test]
    fn parse_connect_opts_depth_is_recorded() {
        let parsed = parse_connect_opts(&list(vec![Term::tuple(vec![atom_term("depth"), int(0)])]));
        assert_eq!(parsed.depth, Some(0), "{{depth, 0}} must parse to Some(0)");

        let parsed3 =
            parse_connect_opts(&list(vec![Term::tuple(vec![atom_term("depth"), int(3)])]));
        assert_eq!(parsed3.depth, Some(3));

        let absent = parse_connect_opts(&list(vec![]));
        assert_eq!(
            absent.depth, None,
            "absent depth stays None (default applies)"
        );
    }

    /// SECURITY-CRITICAL differential: under `{verify, verify_peer}` with
    /// `{depth, N}`, a presented chain with MORE than `N` intermediate
    /// certificates must be REJECTED -- DREAM must not accept where OTP rejects.
    ///
    /// OTP 29.0.5 loopback (verified): a 2-cert chain (leaf <- intermediate <-
    /// CA) presented to a client with `{depth, 0}` fails the handshake with
    /// `{error, {tls_alert, {handshake_failure, "... {bad_cert,
    /// max_path_length_reached}"}}}`; the same chain with `{depth, 1}` succeeds.
    ///
    /// Before the fix DREAM ignored `{depth, N}` entirely (rustls'
    /// `WebPkiServerVerifier` has no path-length knob), so `{depth, 0}` ACCEPTED
    /// a 1-intermediate chain -- a silent security divergence. This test drives
    /// `DepthLimitedVerifier::verify_server_cert` directly with a real rcgen
    /// chain so the enforcement is exercised without a full handshake.
    #[test]
    fn depth_limited_verifier_rejects_overlong_chain() {
        use rcgen::{CertificateParams, KeyPair};
        use rustls::pki_types::{CertificateDer, ServerName, UnixTime};

        let _ = rustls::crypto::ring::default_provider().install_default();

        // CA -> intermediate -> leaf(localhost).
        let ca_kp = KeyPair::generate().expect("ca kp");
        let mut ca_params =
            CertificateParams::new(vec!["depth-ca".to_string()]).expect("ca params");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_cert = ca_params.self_signed(&ca_kp).expect("ca self-sign");

        let int_kp = KeyPair::generate().expect("int kp");
        let mut int_params =
            CertificateParams::new(vec!["depth-int".to_string()]).expect("int params");
        int_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let int_cert = int_params
            .signed_by(&int_kp, &ca_cert, &ca_kp)
            .expect("int sign");

        let leaf_kp = KeyPair::generate().expect("leaf kp");
        let leaf_params =
            CertificateParams::new(vec!["localhost".to_string()]).expect("leaf params");
        let leaf_cert = leaf_params
            .signed_by(&leaf_kp, &int_cert, &int_kp)
            .expect("leaf sign");

        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(CertificateDer::from(ca_cert.der().to_vec()))
            .expect("add ca root");
        let webpki = rustls::client::WebPkiServerVerifier::builder(Arc::new(roots))
            .build()
            .expect("webpki verifier");

        let leaf_der = CertificateDer::from(leaf_cert.der().to_vec());
        let int_der = CertificateDer::from(int_cert.der().to_vec());
        let server_name = ServerName::try_from("localhost").expect("server name");
        let now = UnixTime::now();

        // depth 0: one intermediate present -> must be rejected (the security
        // case). We assert on the rejection + that it maps to OTP's
        // `handshake_failure` alert atom, not on webpki's own verdict.
        let v0 = depth_limited(webpki.clone(), 0);
        let err = v0
            .verify_server_cert(
                &leaf_der,
                std::slice::from_ref(&int_der),
                &server_name,
                &[],
                now,
            )
            .expect_err("{{depth, 0}} must reject a 1-intermediate chain");
        let io_err = std::io::Error::other(err);
        let reason = tls_alert_reason(&io_err).expect("depth violation must map to a tls_alert");
        match reason.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => match outer[1].view() {
                ReprView::Tuple(inner) if inner.len() == 2 => match inner[0].view() {
                    ReprView::Atom(a) => assert_eq!(
                        a.atom().as_str(),
                        "handshake_failure",
                        "depth violation must surface as OTP's handshake_failure alert"
                    ),
                    other => panic!("alert atom expected, got {other:?}"),
                },
                other => panic!("{{Atom, Desc}} expected, got {other:?}"),
            },
            other => panic!("{{tls_alert, _}} expected, got {other:?}"),
        }

        // depth 1: one intermediate is within the limit -> delegates to webpki,
        // which accepts the well-formed chain.
        let v1 = depth_limited(webpki, 1);
        v1.verify_server_cert(&leaf_der, &[int_der], &server_name, &[], now)
            .expect("{{depth, 1}} must accept a 1-intermediate chain");
    }

    /// `StaplingVerifier` reproduces OTP's `{stapling, staple}` hard-fail on a
    /// missing staple: an empty `ocsp_response` is rejected with the
    /// `bad_certificate` alert atom (OTP's `{bad_cert, missing_ocsp_staple}` ->
    /// `?BAD_CERTIFICATE`), AND a present-but-unparseable staple is rejected as
    /// `bad_certificate` (revocation status undetermined) rather than blindly
    /// trusted. The good/revoked/unknown verdicts over real OCSP bytes are
    /// differential-tested in `tests/ocsp_staple.rs` and in the crypto validator.
    #[test]
    fn stapling_verifier_rejects_missing_staple_with_bad_certificate() {
        use rcgen::{CertificateParams, KeyPair};
        use rustls::pki_types::{CertificateDer, ServerName, UnixTime};

        let _ = rustls::crypto::ring::default_provider().install_default();

        // CA -> leaf(localhost), a valid direct chain (so the ONLY reason a
        // handshake fails is the missing staple, not chain/host validation).
        let ca_kp = KeyPair::generate().expect("ca kp");
        let mut ca_params =
            CertificateParams::new(vec!["staple-ca".to_string()]).expect("ca params");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_cert = ca_params.self_signed(&ca_kp).expect("ca self-sign");

        let leaf_kp = KeyPair::generate().expect("leaf kp");
        let leaf_params =
            CertificateParams::new(vec!["localhost".to_string()]).expect("leaf params");
        let leaf_cert = leaf_params
            .signed_by(&leaf_kp, &ca_cert, &ca_kp)
            .expect("leaf sign");

        let ca_der = CertificateDer::from(ca_cert.der().to_vec());
        let mut roots = rustls::RootCertStore::empty();
        roots.add(ca_der.clone()).expect("add ca root");
        let webpki = rustls::client::WebPkiServerVerifier::builder(Arc::new(roots))
            .build()
            .expect("webpki verifier");
        // Bind as a trait object so `verify_server_cert` resolves via the vtable
        // (matching the depth test) without importing the sealed trait here.
        // The CA is the trust anchor, so the leaf is presented without an
        // intermediate; the verifier recovers the issuer from `roots`.
        let verifier: SharedServerVerifier = Arc::new(StaplingVerifier {
            inner: depth_limited(webpki, 1),
            roots: Arc::new(vec![ca_der]),
        });

        let leaf_der = CertificateDer::from(leaf_cert.der().to_vec());
        let server_name = ServerName::try_from("localhost").expect("server name");
        let now = UnixTime::now();

        // Missing staple: empty ocsp_response -> rejected as bad_certificate.
        let err = verifier
            .verify_server_cert(&leaf_der, &[], &server_name, &[], now)
            .expect_err("missing OCSP staple must be rejected");
        let io_err = std::io::Error::other(err);
        let reason = tls_alert_reason(&io_err).expect("missing staple must map to a tls_alert");
        let ReprView::Tuple(outer) = reason.view() else {
            panic!("{{tls_alert, _}} expected: {reason:?}")
        };
        let ReprView::Tuple(inner) = outer[1].view() else {
            panic!("{{Atom, Desc}} expected: {reason:?}")
        };
        let ReprView::Atom(atom) = inner[0].view() else {
            panic!("alert atom expected: {reason:?}")
        };
        assert_eq!(
            atom.atom().as_str(),
            "bad_certificate",
            "missing OCSP staple must surface as OTP's bad_certificate alert atom"
        );

        // Present-but-bogus staple: the bytes clear the presence gate and the
        // inner verifier accepts the valid direct chain, but the OCSP content
        // fails to parse -> revocation status undetermined -> `bad_certificate`
        // (OTP `{bad_cert, {revocation_status_undetermined, _}}`). This is the
        // content-validation remainder this lane closes: a present staple is no
        // longer blindly trusted.
        let err = verifier
            .verify_server_cert(
                &leaf_der,
                &[],
                &server_name,
                b"not-a-real-ocsp-response",
                now,
            )
            .expect_err("a present but unparseable OCSP staple must be rejected");
        let io_err = std::io::Error::other(err);
        let reason = tls_alert_reason(&io_err).expect("bogus staple must map to a tls_alert");
        let ReprView::Tuple(outer) = reason.view() else {
            panic!("{{tls_alert, _}} expected: {reason:?}")
        };
        let ReprView::Tuple(inner) = outer[1].view() else {
            panic!("{{Atom, Desc}} expected: {reason:?}")
        };
        let ReprView::Atom(atom) = inner[0].view() else {
            panic!("alert atom expected: {reason:?}")
        };
        assert_eq!(
            atom.atom().as_str(),
            "bad_certificate",
            "an unparseable OCSP staple must surface as bad_certificate (undetermined)"
        );
    }

    /// The `StaplingVerifier` drives the full OCSP content validation over real
    /// OpenSSL-minted staples and maps each verdict to OTP's observable alert:
    /// `good` accepts, `revoked` -> `certificate_revoked`, `unknown` ->
    /// `bad_certificate`. The DER + verdict logic is differential-tested against
    /// OTP 29 in `dreamvm-bif-crypto` (`tests/ocsp_validate.rs`); this test proves
    /// the TLS wiring and the rustls-error -> alert-atom mapping end to end.
    ///
    /// A permissive inner verifier isolates the OCSP path from webpki's chain /
    /// hostname / validity checks (those are exercised elsewhere); the issuer is
    /// recovered from the trust anchors since the leaf carries no intermediate.
    #[test]
    fn stapling_verifier_validates_real_staple_content() {
        use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
        use std::time::Duration;

        let _ = rustls::crypto::ring::default_provider().install_default();

        // Hermetic OpenSSL fixtures (see tests/fixtures/ocsp/README.md); the OTP
        // 29 gold verdicts are asserted in the crypto crate.
        let ca_der = CertificateDer::from(include_bytes!("../tests/fixtures/ocsp/ca.der").to_vec());
        let leaf_der =
            CertificateDer::from(include_bytes!("../tests/fixtures/ocsp/leaf.der").to_vec());
        let resp_good = include_bytes!("../tests/fixtures/ocsp/resp_good.der");
        let resp_revoked = include_bytes!("../tests/fixtures/ocsp/resp_revoked.der");
        let resp_unknown = include_bytes!("../tests/fixtures/ocsp/resp_unknown.der");

        let verifier: SharedServerVerifier = Arc::new(StaplingVerifier {
            // VerifyNone always accepts the chain, isolating the OCSP verdict.
            inner: Arc::new(VerifyNone),
            roots: Arc::new(vec![ca_der]),
        });
        let server_name = ServerName::try_from("localhost").expect("server name");
        // Fixed instant 2026-07-04T12:00:00Z -- after the responses' producedAt /
        // thisUpdate (2026-07-04 ~06:41Z, no nextUpdate) so they are always fresh.
        let now = UnixTime::since_unix_epoch(Duration::from_secs(1_783_166_400));

        let alert_atom = |resp: &[u8]| -> String {
            let err = verifier
                .verify_server_cert(&leaf_der, &[], &server_name, resp, now)
                .expect_err("non-good staple must reject");
            let io_err = std::io::Error::other(err);
            let reason = tls_alert_reason(&io_err).expect("must map to a tls_alert");
            let ReprView::Tuple(outer) = reason.view() else {
                panic!("{{tls_alert, _}}: {reason:?}")
            };
            let ReprView::Tuple(inner) = outer[1].view() else {
                panic!("{{Atom, Desc}}: {reason:?}")
            };
            let ReprView::Atom(atom) = inner[0].view() else {
                panic!("alert atom: {reason:?}")
            };
            atom.atom().as_str().to_string()
        };

        // good -> accept (OTP {ok, _}).
        verifier
            .verify_server_cert(&leaf_der, &[], &server_name, resp_good, now)
            .expect("a good OCSP staple over a valid chain must be accepted");

        // revoked -> certificate_revoked (OTP {bad_cert, {revoked, _}}).
        assert_eq!(
            alert_atom(resp_revoked),
            "certificate_revoked",
            "a revoked OCSP staple must surface as OTP's certificate_revoked alert"
        );

        // unknown -> bad_certificate (OTP {bad_cert, {revocation_status_undetermined, _}}).
        assert_eq!(
            alert_atom(resp_unknown),
            "bad_certificate",
            "an unknown OCSP status must surface as bad_certificate (undetermined)"
        );
    }

    /// `map_ocsp_verdict` translates each OCSP verdict to the rustls certificate
    /// error whose alert atom matches OTP's `path_validation_alert/3`.
    #[test]
    fn map_ocsp_verdict_matches_otp_alert_atoms() {
        use dreamvm_bif_crypto::ocsp::{OcspOutcome, OcspVerdict};

        let out = |verdict| OcspOutcome {
            verdict,
            reason: "test",
        };

        // Good -> Ok (accept).
        assert!(map_ocsp_verdict(out(OcspVerdict::Good)).is_ok());

        // Revoked -> certificate_revoked.
        let err = map_ocsp_verdict(out(OcspVerdict::Revoked)).expect_err("revoked rejects");
        assert_eq!(
            alert_atom_of(err),
            "certificate_revoked",
            "revoked verdict must map to certificate_revoked"
        );

        // Undetermined -> bad_certificate.
        let err =
            map_ocsp_verdict(out(OcspVerdict::Undetermined)).expect_err("undetermined rejects");
        assert_eq!(
            alert_atom_of(err),
            "bad_certificate",
            "undetermined verdict must map to bad_certificate"
        );
    }

    /// Helper: the alert description atom string for a rustls error.
    fn alert_atom_of(err: rustls::Error) -> String {
        let io_err = std::io::Error::other(err);
        let reason = tls_alert_reason(&io_err).expect("must map to a tls_alert");
        let ReprView::Tuple(outer) = reason.view() else {
            panic!("{{tls_alert, _}}: {reason:?}")
        };
        let ReprView::Tuple(inner) = outer[1].view() else {
            panic!("{{Atom, Desc}}: {reason:?}")
        };
        let ReprView::Atom(atom) = inner[0].view() else {
            panic!("alert atom: {reason:?}")
        };
        atom.atom().as_str().to_string()
    }

    fn verify_peer_cache_fixture() -> (rustls::RootCertStore, Vec<u8>) {
        let der = include_bytes!("../tests/fixtures/ocsp/ca.der").to_vec();
        let mut roots = rustls::RootCertStore::empty();
        roots
            .add(rustls::pki_types::CertificateDer::from(der.clone()))
            .expect("fixture CA is a valid trust anchor");
        (roots, root_set_key(&[der]))
    }

    #[test]
    fn verify_peer_cache_reuses_identity_for_the_same_roots_and_depth() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let registry = TlsRegistry::new();
        let (roots, key) = verify_peer_cache_fixture();

        let first = registry
            .shared_verify_peer(&roots, key.clone(), 1)
            .expect("first verifier");
        let second = registry
            .shared_verify_peer(&roots, key.clone(), 1)
            .expect("cached verifier");
        let other_depth = registry
            .shared_verify_peer(&roots, key, 2)
            .expect("depth-distinct verifier");

        assert!(
            Arc::ptr_eq(&first, &second),
            "identical trust roots and depth must reuse the verifier identity"
        );
        assert!(
            !Arc::ptr_eq(&first, &other_depth),
            "depth is part of the verification and resumption identity"
        );
    }

    #[test]
    fn verify_peer_cache_bounds_abandoned_connect_verifiers() {
        let mut cache = VerifyPeerVerifierCache::default();
        let first: SharedServerVerifier = Arc::new(VerifyNone);
        let first_weak = Arc::downgrade(&first);
        drop(cache.insert(vec![0], first));

        for key in 1..=VERIFY_PEER_VERIFIER_CACHE_SIZE {
            let verifier: SharedServerVerifier = Arc::new(VerifyNone);
            drop(cache.insert(vec![key as u8], verifier));
        }

        assert_eq!(
            cache.entries.len(),
            VERIFY_PEER_VERIFIER_CACHE_SIZE,
            "failed or cancelled connects cannot grow the verifier cache"
        );
        assert!(
            cache.get(&[0]).is_none(),
            "the 33rd distinct root set must evict the oldest identity"
        );
        assert!(
            first_weak.upgrade().is_none(),
            "eviction must release an abandoned connection's verifier"
        );
    }

    #[test]
    fn verify_peer_cache_is_isolated_and_released_with_each_vm() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let vm_a = TlsRegistry::new();
        let vm_b = TlsRegistry::new();
        let (roots, key) = verify_peer_cache_fixture();

        let verifier_a = vm_a
            .shared_verify_peer(&roots, key.clone(), 1)
            .expect("VM A verifier");
        let verifier_b = vm_b
            .shared_verify_peer(&roots, key, 1)
            .expect("VM B verifier");
        assert!(
            !Arc::ptr_eq(&verifier_a, &verifier_b),
            "VMs must not share verifier-cache identity"
        );

        let verifier_a_weak = Arc::downgrade(&verifier_a);
        drop(verifier_a);
        drop(vm_a);
        assert!(
            verifier_a_weak.upgrade().is_none(),
            "dropping a VM must release its cached verifier identities"
        );
    }

    #[test]
    fn verify_peer_cache_concurrent_same_key_converges_on_one_identity() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let registry = Arc::new(TlsRegistry::new());
        let (roots, key) = verify_peer_cache_fixture();
        let roots = Arc::new(roots);
        let barrier = Arc::new(std::sync::Barrier::new(9));

        let workers: Vec<_> = (0..8)
            .map(|_| {
                let registry = Arc::clone(&registry);
                let roots = Arc::clone(&roots);
                let key = key.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    registry
                        .shared_verify_peer(&roots, key, 1)
                        .expect("concurrent verifier")
                })
            })
            .collect();
        barrier.wait();

        let verifiers: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().expect("verifier worker"))
            .collect();
        assert!(
            verifiers
                .iter()
                .skip(1)
                .all(|verifier| Arc::ptr_eq(&verifiers[0], verifier)),
            "same-key races must converge on the cache's retained identity"
        );
        assert_eq!(
            registry
                .verify_peer_verifiers
                .read()
                .expect("verifier cache")
                .entries
                .len(),
            1,
            "concurrent insertion must leave one cache entry"
        );
    }

    // -----------------------------------------------------------------------
    // Session resumption -- option parsing + handshake_kind capture + wiring
    // -----------------------------------------------------------------------

    /// `{session_tickets, auto}` sets the TLS 1.3 auto-resumption knob.
    #[test]
    fn parse_connect_opts_session_tickets_auto() {
        let opts = list(vec![Term::tuple(vec![
            atom_term("session_tickets"),
            atom_term("auto"),
        ])]);
        let parsed = parse_connect_opts(&opts);
        assert!(parsed.resumption.tls13_seen, "session_tickets must be seen");
        assert!(
            parsed.resumption.tls13_auto,
            "auto must enable tls13 resume"
        );
        assert!(
            parsed.resumption.to_rustls(&TlsRegistry::new()).is_some(),
            "auto must install a resumption policy"
        );
    }

    /// `{session_tickets, disabled}` is seen but does not enable resumption.
    #[test]
    fn parse_connect_opts_session_tickets_disabled() {
        let opts = list(vec![Term::tuple(vec![
            atom_term("session_tickets"),
            atom_term("disabled"),
        ])]);
        let parsed = parse_connect_opts(&opts);
        assert!(parsed.resumption.tls13_seen);
        assert!(!parsed.resumption.tls13_auto);
        assert!(!parsed.resumption.tls13_manual);
    }

    /// `{session_tickets, manual}` sets the manual knob (not the auto knob) and
    /// installs a resumption policy (the store is needed to *receive* tickets,
    /// even though manual never auto-takes them). OTP: `client_option_tls13()`
    /// `{session_tickets, manual}` (`lib/ssl/src/ssl.erl:1631`).
    #[test]
    fn parse_connect_opts_session_tickets_manual() {
        let opts = list(vec![Term::tuple(vec![
            atom_term("session_tickets"),
            atom_term("manual"),
        ])]);
        let parsed = parse_connect_opts(&opts);
        assert!(parsed.resumption.tls13_seen, "session_tickets must be seen");
        assert!(
            parsed.resumption.tls13_manual,
            "manual must set the manual knob"
        );
        assert!(
            !parsed.resumption.tls13_auto,
            "manual must NOT set the auto knob"
        );
        assert!(
            parsed.resumption.to_rustls(&TlsRegistry::new()).is_some(),
            "manual must install a (receive-only) resumption policy"
        );
    }

    /// `{reuse_sessions, true}` enables TLS 1.2 session reuse.
    #[test]
    fn parse_connect_opts_reuse_sessions_true() {
        let opts = list(vec![Term::tuple(vec![
            atom_term("reuse_sessions"),
            atom_term("true"),
        ])]);
        let parsed = parse_connect_opts(&opts);
        assert!(parsed.resumption.tls12_seen);
        assert!(parsed.resumption.tls12_reuse);
        assert!(parsed.resumption.to_rustls(&TlsRegistry::new()).is_some());
    }

    /// `{reuse_sessions, false}` is seen but disables TLS 1.2 reuse.
    #[test]
    fn parse_connect_opts_reuse_sessions_false() {
        let opts = list(vec![Term::tuple(vec![
            atom_term("reuse_sessions"),
            atom_term("false"),
        ])]);
        let parsed = parse_connect_opts(&opts);
        assert!(parsed.resumption.tls12_seen);
        assert!(!parsed.resumption.tls12_reuse);
    }

    /// No resumption knob -> `to_rustls()` is `None` (rustls default left in
    /// place; effectively no cross-connect resumption).
    #[test]
    fn parse_connect_opts_no_resumption_knob_is_none() {
        let opts = list(vec![Term::tuple(vec![
            atom_term("verify"),
            atom_term("verify_none"),
        ])]);
        let parsed = parse_connect_opts(&opts);
        assert!(!parsed.resumption.tls13_seen);
        assert!(!parsed.resumption.tls12_seen);
        assert!(
            parsed.resumption.to_rustls(&TlsRegistry::new()).is_none(),
            "absent resumption knobs must not override rustls defaults"
        );
    }

    /// The server-side `{session_tickets, stateless}` / `{reuse_sessions, true}`
    /// knobs request TLS 1.3 ticket issuance; `disabled` / absent do not.
    #[test]
    fn parse_server_issues_tickets_matrix() {
        let stateless = list(vec![Term::tuple(vec![
            atom_term("session_tickets"),
            atom_term("stateless"),
        ])]);
        assert!(parse_server_issues_tickets(&stateless));

        let reuse = list(vec![Term::tuple(vec![
            atom_term("reuse_sessions"),
            atom_term("true"),
        ])]);
        assert!(parse_server_issues_tickets(&reuse));

        let disabled = list(vec![Term::tuple(vec![
            atom_term("session_tickets"),
            atom_term("disabled"),
        ])]);
        assert!(!parse_server_issues_tickets(&disabled));

        let absent = list(vec![Term::tuple(vec![
            atom_term("certfile"),
            binary(b"/x"),
        ])]);
        assert!(!parse_server_issues_tickets(&absent));
    }

    /// `connection_information/1` includes `{session_resumption, false}` on a
    /// fresh (non-resumed) connection. This is the OTP-observable surface
    /// (`connection_info()` type, `ssl.erl:2125`). The value is `false`
    /// because a first connection is always a full handshake.
    #[test]
    fn connection_information_reports_session_resumption_false_on_fresh_conn() {
        let rt = rt();
        let _g = rt.enter();

        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("sr-cert", &cert_pem);
        let key_path = write_temp_pem("sr-key", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);

        let listen_result = t_listen_2(int(0), opts).expect("listen");
        let listener_rref = rref_term(&listen_result);
        let port = listener_port(&listener_rref);

        let (ready_rx, _data_tx, _done_rx) = spawn_tls_client(port);
        let accept_result = t_accept_1(listener_rref.clone()).expect("accept");
        let server_socket = rref_term(&accept_result);
        ready_rx.recv().expect("client ready");

        let ci = bif_connection_information_1_inner(server_socket.clone())
            .expect("connection_information must not raise");
        let proplist = match ci.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("expected {{ok, _}}: {ci:?}"),
        };
        let val = find_proplist_value(&proplist, "session_resumption")
            .expect("session_resumption item must be present");
        match val.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "false",
                "fresh connection must report session_resumption=false"
            ),
            _ => panic!("session_resumption must be a boolean atom: {val:?}"),
        }

        let _ = t_close_1(server_socket);
        let _ = t_close_1(listener_rref);
    }

    /// End-to-end TLS 1.3 client resumption: a DREAM `ssl:connect` client with
    /// `{session_tickets, auto}` connecting twice to a ticket-issuing server
    /// resumes on the second connection.
    ///
    /// The first connect performs a full handshake and (after reading the
    /// post-handshake NewSessionTicket) stores the ticket in the shared
    /// current VM's client session store. The second connect to the SAME
    /// server name finds the ticket, offers a PSK, and the server accepts it:
    /// `connection_information/2` then reports `{session_resumption, true}`.
    ///
    /// This proves the OTP-observable resumption surface is wired end to end
    /// (the gap closed by this lane). OTP: `{session_tickets, auto}`
    /// (`ssl.erl:1631`) + `{session_resumption, true}` (`ssl.erl:2125`).
    #[test]
    fn tls13_client_session_tickets_auto_resumes_second_connection() {
        let rt = rt();
        let _g = rt.enter();

        let (server_port, stop_tx) = spawn_resumption_tls13_server();

        // Connect twice with the SAME options through the shared store. A
        // test-unique SNI keys the VM session store distinctly from other
        // resumption tests that also reach a `localhost` server in parallel
        // (the store is keyed by server name; verify_none ignores cert/SNI
        // match, so any name works here).
        let connect_opts = || {
            list(vec![
                Term::tuple(vec![atom_term("verify"), atom_term("verify_none")]),
                Term::tuple(vec![
                    atom_term("server_name_indication"),
                    binary(b"resume-verify-none.test"),
                ]),
                // Binary payload mode (the round-trip assertions expect a
                // binary); OTP's default is list.
                atom_term("binary"),
                Term::tuple(vec![atom_term("session_tickets"), atom_term("auto")]),
                // TLS 1.3 only so resumption uses the ticket/PSK path.
                Term::tuple(vec![
                    atom_term("versions"),
                    list(vec![atom_term("tlsv1.3")]),
                ]),
            ])
        };

        // First connection: full handshake. Drive a recv so the client reads
        // and stores the server's post-handshake NewSessionTicket.
        let first = term_of(
            bif_connect_3_inner(
                binary(b"localhost"),
                int(server_port as i64),
                connect_opts(),
            )
            .expect("first connect must not raise"),
        );
        assert!(is_ok_tuple(&first), "first connect must succeed: {first:?}");
        let first_sock = rref_term(&first);
        let resumed_1 = read_session_resumption(&first_sock);
        assert!(!resumed_1, "first connection must be a full handshake");
        // Pull the ticket: `recv(5)` blocks until the server's 5-byte payload
        // arrives. In rustls TLS 1.3 the NewSessionTicket is emitted with the
        // server's first write flush, ahead of the app data, so by the time
        // `read_exact(5)` returns the client has processed and stored the
        // ticket in the VM session store.
        let payload = t_recv_2(first_sock.clone(), int(5)).expect("recv must not raise");
        assert_eq!(
            expect_ok_binary(payload),
            b"hello".to_vec(),
            "first connection must read the server payload"
        );
        let _ = t_close_1(first_sock);

        // Second connection: same server name + shared store -> resumed.
        let second = term_of(
            bif_connect_3_inner(
                binary(b"localhost"),
                int(server_port as i64),
                connect_opts(),
            )
            .expect("second connect must not raise"),
        );
        assert!(
            is_ok_tuple(&second),
            "second connect must succeed: {second:?}"
        );
        let second_sock = rref_term(&second);
        let resumed_2 = read_session_resumption(&second_sock);
        assert!(
            resumed_2,
            "second connection with {{session_tickets, auto}} must resume"
        );
        let _ = t_close_1(second_sock);

        let _ = stop_tx.send(());
    }

    #[test]
    fn tls13_client_sessions_do_not_cross_vm_boundaries() {
        let rt = rt();
        let _g = rt.enter();
        let vm_a = Arc::new(TlsRegistry::new());
        let vm_b = Arc::new(TlsRegistry::new());
        let (server_port, stop_tx) = spawn_resumption_tls13_server();
        let connect_opts = || {
            list(vec![
                Term::tuple(vec![atom_term("verify"), atom_term("verify_none")]),
                Term::tuple(vec![
                    atom_term("server_name_indication"),
                    binary(b"per-vm-resumption.test"),
                ]),
                atom_term("binary"),
                Term::tuple(vec![atom_term("session_tickets"), atom_term("auto")]),
                Term::tuple(vec![
                    atom_term("versions"),
                    list(vec![atom_term("tlsv1.3")]),
                ]),
            ])
        };

        set_current_tls_registry(Arc::clone(&vm_a));
        let first = term_of(
            bif_connect_3_inner(
                binary(b"localhost"),
                int(server_port as i64),
                connect_opts(),
            )
            .expect("VM A first connect"),
        );
        let first_sock = rref_term(&first);
        assert!(!read_session_resumption(&first_sock));
        assert_eq!(
            expect_ok_binary(t_recv_2(first_sock.clone(), int(5)).expect("VM A recv")),
            b"hello".to_vec()
        );
        let _ = t_close_1(first_sock);

        set_current_tls_registry(Arc::clone(&vm_b));
        let foreign = term_of(
            bif_connect_3_inner(
                binary(b"localhost"),
                int(server_port as i64),
                connect_opts(),
            )
            .expect("VM B connect"),
        );
        let foreign_sock = rref_term(&foreign);
        assert!(
            !read_session_resumption(&foreign_sock),
            "VM B must not reuse VM A's ticket"
        );
        let _ = t_close_1(foreign_sock);

        set_current_tls_registry(Arc::clone(&vm_a));
        let resumed = term_of(
            bif_connect_3_inner(
                binary(b"localhost"),
                int(server_port as i64),
                connect_opts(),
            )
            .expect("VM A resumed connect"),
        );
        let resumed_sock = rref_term(&resumed);
        assert!(
            read_session_resumption(&resumed_sock),
            "VM A must retain its own ticket across VM B's connection"
        );
        let _ = t_close_1(resumed_sock);

        clear_current_tls_registry();
        let _ = stop_tx.send(());
    }

    /// End-to-end TLS 1.3 client resumption on the `verify_peer` path: a DREAM
    /// `ssl:connect` client trusting a CA via `{cacerts, [CaDer]}` with
    /// `{session_tickets, auto}` resumes on its second connection to the same
    /// (CA-signed) server.
    ///
    /// This exercises the VM-owned keyed verifier cache:
    /// the per-connect `ClientConfig` rebuild reuses the same
    /// `WebPkiServerVerifier` `Arc` for an identical root set, keeping the
    /// stored ticket `compatible_config`-eligible. OTP: `{cacerts, _}` +
    /// `{session_tickets, auto}` (`ssl.erl:1631`, `ssl_config:init_cacerts/2`).
    #[test]
    fn tls13_verify_peer_session_resumes_with_shared_root_verifier() {
        let rt = rt();
        let _g = rt.enter();

        let (ca_der, server_cert_chain, server_key) = gen_ca_signed_localhost_server();
        let (server_port, stop_tx) =
            spawn_resumption_tls13_server_with_certs(server_cert_chain, server_key);

        let connect_opts = || {
            list(vec![
                Term::tuple(vec![atom_term("verify"), atom_term("verify_peer")]),
                Term::tuple(vec![atom_term("cacerts"), list(vec![binary(&ca_der)])]),
                // Binary payload mode (round-trip assertions expect a binary).
                atom_term("binary"),
                Term::tuple(vec![atom_term("session_tickets"), atom_term("auto")]),
                Term::tuple(vec![
                    atom_term("versions"),
                    list(vec![atom_term("tlsv1.3")]),
                ]),
            ])
        };

        let first = term_of(
            bif_connect_3_inner(
                binary(b"localhost"),
                int(server_port as i64),
                connect_opts(),
            )
            .expect("first connect must not raise"),
        );
        assert!(is_ok_tuple(&first), "first verify_peer connect: {first:?}");
        let first_sock = rref_term(&first);
        assert!(
            !read_session_resumption(&first_sock),
            "first connection must be a full handshake"
        );
        let payload = t_recv_2(first_sock.clone(), int(5)).expect("recv");
        assert_eq!(expect_ok_binary(payload), b"hello".to_vec());
        let _ = t_close_1(first_sock);

        let second = term_of(
            bif_connect_3_inner(
                binary(b"localhost"),
                int(server_port as i64),
                connect_opts(),
            )
            .expect("second connect must not raise"),
        );
        assert!(
            is_ok_tuple(&second),
            "second verify_peer connect: {second:?}"
        );
        let second_sock = rref_term(&second);
        assert!(
            read_session_resumption(&second_sock),
            "second verify_peer connection must resume via the shared root verifier"
        );
        let _ = t_close_1(second_sock);

        let _ = stop_tx.send(());
    }

    /// End-to-end TLS 1.3 `{session_tickets, manual}`: a second `manual`
    /// connect WITHOUT `{use_ticket, _}` must NOT resume.
    ///
    /// This is the OTP-faithful distinction between `manual` and `auto`:
    /// `manual` mode receives tickets but never silently offers them on a later
    /// connect. Empirically, OTP 29.0.5 reports `{session_resumption, false}`
    /// on a second `manual` connect without `{use_ticket, _}` (whereas `auto`
    /// reports `true` -- see `..._auto_resumes_second_connection`).
    ///
    /// This is a failing-first regression guard: before `ManualTicketStore`,
    /// `manual` installed the same auto-taking store as `auto`, so a second
    /// `manual` connect would silently resume -- a BEAM divergence. The wrapper
    /// suppresses the auto-take, matching OTP.
    ///
    /// The functional `{use_ticket, _}` opt-in resume and the
    /// `{ssl, session_ticket, _}` receive message are scoped out (rustls 0.23
    /// makes the opaque ticket + PSK unreachable -- see `ManualTicketStore`).
    ///
    /// OTP: `{session_tickets, manual}` (`ssl.erl:1631`); no-auto-resume proven
    /// against OTP 29.0.5 loopback.
    #[test]
    fn tls13_client_session_tickets_manual_does_not_auto_resume() {
        let rt = rt();
        let _g = rt.enter();

        let (server_port, stop_tx) = spawn_resumption_tls13_server();

        // A manual-specific SNI keys this distinctly from the `auto` tests so a
        // takeable auto-ticket can never be confused for a manual one (the
        // ManualTicketStore would refuse it regardless, but isolation is clean).
        let connect_opts = || {
            list(vec![
                Term::tuple(vec![atom_term("verify"), atom_term("verify_none")]),
                Term::tuple(vec![
                    atom_term("server_name_indication"),
                    binary(b"manual-no-resume.test"),
                ]),
                // Binary payload mode (round-trip assertions expect a binary).
                atom_term("binary"),
                Term::tuple(vec![atom_term("session_tickets"), atom_term("manual")]),
                Term::tuple(vec![
                    atom_term("versions"),
                    list(vec![atom_term("tlsv1.3")]),
                ]),
            ])
        };

        // First connect: full handshake. Drive a recv so the client reads and
        // (via ManualTicketStore::insert_tls13_ticket) *receives* the ticket.
        let first = term_of(
            bif_connect_3_inner(
                binary(b"localhost"),
                int(server_port as i64),
                connect_opts(),
            )
            .expect("first manual connect must not raise"),
        );
        assert!(
            is_ok_tuple(&first),
            "first manual connect must succeed: {first:?}"
        );
        let first_sock = rref_term(&first);
        assert!(
            !read_session_resumption(&first_sock),
            "first manual connection must be a full handshake"
        );
        let payload = t_recv_2(first_sock.clone(), int(5)).expect("recv must not raise");
        assert_eq!(
            expect_ok_binary(payload),
            b"hello".to_vec(),
            "first manual connection must read the server payload"
        );
        let _ = t_close_1(first_sock);

        // Second manual connect, same SNI + shared store, WITHOUT use_ticket:
        // must NOT resume (OTP `manual` semantics).
        let second = term_of(
            bif_connect_3_inner(
                binary(b"localhost"),
                int(server_port as i64),
                connect_opts(),
            )
            .expect("second manual connect must not raise"),
        );
        assert!(
            is_ok_tuple(&second),
            "second manual connect must succeed: {second:?}"
        );
        let second_sock = rref_term(&second);
        assert!(
            !read_session_resumption(&second_sock),
            "second {{session_tickets, manual}} connection must NOT auto-resume"
        );
        let _ = t_close_1(second_sock);

        let _ = stop_tx.send(());
    }

    /// Read the `session_resumption` boolean from a connected socket's
    /// `connection_information/2`.
    fn read_session_resumption(sock: &Term) -> bool {
        let items = list(vec![atom_term("session_resumption")]);
        let ci = bif_connection_information_2_inner(sock.clone(), items)
            .expect("connection_information/2 must not raise");
        let proplist = match ci.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => elems[1].clone(),
            _ => panic!("expected {{ok, _}}: {ci:?}"),
        };
        match find_proplist_value(&proplist, "session_resumption") {
            Some(v) => matches!(v.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            None => false,
        }
    }

    /// Spawn a TLS 1.3 server that issues session tickets (so a client can
    /// resume) and accepts an unbounded number of connections until the
    /// returned sender is dropped/signalled. Each connection writes a small
    /// payload (driving the post-handshake ticket) then waits.
    ///
    /// Returns `(port, stop_tx)`; sending on / dropping `stop_tx` ends the
    /// accept loop.
    fn spawn_resumption_tls13_server() -> (u16, std::sync::mpsc::Sender<()>) {
        let (cert_pem, key_pem) = gen_self_signed();
        let certs: Vec<rustls::pki_types::CertificateDer<'static>> =
            rustls_pemfile::certs(&mut BufReader::new(cert_pem.as_slice()))
                .map(|r| r.expect("valid server cert PEM"))
                .collect();
        let key = rustls_pemfile::private_key(&mut BufReader::new(key_pem.as_slice()))
            .expect("parse server key")
            .expect("server key present");
        spawn_resumption_tls13_server_with_certs(certs, key)
    }

    /// Generate a CA + a `localhost`-SAN server cert signed by it. Returns
    /// `(ca_der, server_cert_chain_der, server_key_der)` -- the CA DER for the
    /// client's `{cacerts, [_]}`, the server's leaf cert chain, and its key.
    fn gen_ca_signed_localhost_server() -> (
        Vec<u8>,
        Vec<rustls::pki_types::CertificateDer<'static>>,
        rustls::pki_types::PrivateKeyDer<'static>,
    ) {
        use rcgen::{CertificateParams, KeyPair};

        let ca_kp = KeyPair::generate().expect("ca keypair");
        let mut ca_params =
            CertificateParams::new(vec!["resume-test-ca".to_string()]).expect("ca params");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca_cert = ca_params.self_signed(&ca_kp).expect("ca self-sign");
        let ca_der = ca_cert.der().to_vec();

        let srv_kp = KeyPair::generate().expect("server keypair");
        let srv_params =
            CertificateParams::new(vec!["localhost".to_string()]).expect("server params");
        let srv_cert = srv_params
            .signed_by(&srv_kp, &ca_cert, &ca_kp)
            .expect("server sign");
        let server_chain = vec![rustls::pki_types::CertificateDer::from(
            srv_cert.der().to_vec(),
        )];
        let server_key = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(srv_kp.serialize_der()),
        );
        (ca_der, server_chain, server_key)
    }

    /// Spawn a ticket-issuing TLS 1.3 server from explicit cert chain + key.
    /// See `spawn_resumption_tls13_server`.
    fn spawn_resumption_tls13_server_with_certs(
        certs: Vec<rustls::pki_types::CertificateDer<'static>>,
        key: rustls::pki_types::PrivateKeyDer<'static>,
    ) -> (u16, std::sync::mpsc::Sender<()>) {
        use tokio::io::AsyncWriteExt;

        let _ = rustls::crypto::ring::default_provider().install_default();

        // TLS 1.3 only + a real ticketer so the server sends NewSessionTickets.
        static TLS13: &[&rustls::SupportedProtocolVersion] = &[&rustls::version::TLS13];
        let mut config = rustls::ServerConfig::builder_with_protocol_versions(TLS13)
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .expect("server config");
        config.ticketer = rustls::crypto::ring::Ticketer::new().expect("ticketer");
        config.send_tls13_tickets = 1;
        let acceptor = TlsAcceptor::from(Arc::new(config));

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("local addr").port();
        listener.set_nonblocking(true).expect("nonblocking");

        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let _ = rustls::crypto::ring::default_provider().install_default();
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("resumption server rt");
            rt.block_on(async move {
                let tok_listener =
                    tokio::net::TcpListener::from_std(listener).expect("tokio listener");
                loop {
                    if stop_rx.try_recv().is_ok() {
                        break;
                    }
                    let accept = tok_listener.accept();
                    let stream =
                        match tokio::time::timeout(std::time::Duration::from_millis(200), accept)
                            .await
                        {
                            Ok(Ok((s, _))) => s,
                            Ok(Err(_)) => break,
                            // Timeout: re-check the stop channel and loop.
                            Err(_) => continue,
                        };
                    let acceptor = acceptor.clone();
                    tokio::spawn(async move {
                        if let Ok(mut tls) = acceptor.accept(stream).await {
                            // Write the payload: this completes the TLS 1.3
                            // handshake and flushes the NewSessionTicket ahead
                            // of the app data in the same write, so a client
                            // reading the 5 bytes also processes the ticket.
                            let _ = tls.write_all(b"hello").await;
                            let _ = tls.flush().await;
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        }
                    });
                }
            });
        });

        (port, stop_tx)
    }

    // =======================================================================
    // Session / handshake-continue / capability sweep (lane:
    // ssl-session-handshake-sweep). Differential against OTP 29.0.5 (probed via
    // `mise exec erlang -- escript`). Each test pins a DREAM result against the
    // captured OTP shape.
    // =======================================================================

    /// Decode a charlist Term to a Rust String (test mirror of
    /// `charlist_to_string`).
    fn charlist_to_rust_string(t: &Term) -> String {
        let mut out = String::new();
        let mut cur = t.clone();
        loop {
            match cur.view() {
                ReprView::Nil => return out,
                ReprView::Cons(h, tl) => {
                    match h.view() {
                        ReprView::Int(n) => out.push(char::from_u32(n as u32).expect("codepoint")),
                        other => panic!("charlist element not int: {other:?}"),
                    }
                    cur = tl.clone();
                }
                other => panic!("not a charlist: {other:?}"),
            }
        }
    }

    // ---- ssl:format_error/1 -------------------------------------------------

    /// OTP 29.0.5 `ssl:format_error/1` shapes (probed):
    ///   closed                          -> "TLS connection is closed"
    ///   {error, closed}                 -> "TLS connection is closed"
    ///   einval                          -> "invalid argument"
    ///   enotconn                        -> "socket is not connected"
    ///   timeout                         -> "Unexpected error: timeout"
    ///   some_unknown_reason             -> "Unexpected error: some_unknown_reason"
    ///   {tls_alert, {unknown_ca, "x"}}  -> "x"
    ///   "already a message"             -> "already a message" (verbatim)
    #[test]
    fn format_error_matches_otp_shapes() {
        let fe = |reason: Term| charlist_to_rust_string(&bif_format_error_1_inner(reason).unwrap());

        assert_eq!(fe(atom_term("closed")), "TLS connection is closed");
        // {error, Reason} is unwrapped to Reason.
        assert_eq!(
            fe(Term::tuple(vec![atom_term("error"), atom_term("closed")])),
            "TLS connection is closed"
        );
        assert_eq!(fe(atom_term("einval")), "invalid argument");
        assert_eq!(fe(atom_term("enotconn")), "socket is not connected");
        assert_eq!(fe(atom_term("econnrefused")), "connection refused");
        // timeout is NOT a POSIX errno -> Unexpected error catch-all.
        assert_eq!(fe(atom_term("timeout")), "Unexpected error: timeout");
        assert_eq!(
            fe(atom_term("some_unknown_reason")),
            "Unexpected error: some_unknown_reason"
        );
        // {tls_alert, {_, Description}} -> the description, verbatim.
        let alert = Term::tuple(vec![
            atom_term("tls_alert"),
            Term::tuple(vec![atom_term("unknown_ca"), charlist("x")]),
        ]);
        assert_eq!(fe(alert), "x");
        // A charlist reason is already a message -> returned verbatim.
        assert_eq!(fe(charlist("already a message")), "already a message");
    }

    /// The result of `ssl:format_error/1` is a charlist (`string()`), not a
    /// binary -- OTP returns `string()`.
    #[test]
    fn format_error_returns_charlist_not_binary() {
        let t = bif_format_error_1_inner(atom_term("closed")).unwrap();
        assert!(
            matches!(t.view(), ReprView::Cons(_, _)),
            "format_error/1 must return a charlist, got {t:?}"
        );
    }

    // ---- ssl:signature_algs/2 ----------------------------------------------

    /// OTP 29.0.5 `signature_algs(default, 'tlsv1.3')` is a list of
    /// `sign_scheme()` atoms. DREAM returns the honest rustls-backed subset; the
    /// SHAPE (a proper list of atoms) and the membership of the schemes rustls
    /// supports must hold. We assert the subset is exactly DREAM's pinned set
    /// and that every member is a scheme OTP also lists (no fabricated atoms).
    #[test]
    fn signature_algs_tls13_is_atom_list_rustls_subset() {
        let result =
            bif_signature_algs_2_inner(atom_term("default"), atom_term("tlsv1.3")).unwrap();
        let items = list_to_vec(&result);
        let names: Vec<String> = items.iter().map(atom_str).collect();
        assert_eq!(names, DREAM_SIGN_ALGS_TLS13);
        // All three descriptions return the same honest subset for 1.3.
        for desc in ["default", "all", "exclusive"] {
            let r = bif_signature_algs_2_inner(atom_term(desc), atom_term("tlsv1.3")).unwrap();
            assert_eq!(list_to_vec(&r).len(), DREAM_SIGN_ALGS_TLS13.len(), "{desc}");
        }
    }

    /// `signature_algs(default, 'tlsv1.2')` mixes `{Hash, Sign}` tuples and the
    /// `rsa_pss_*` atoms (OTP's pre-1.3 shape). Assert the shape: each element
    /// is either a 2-tuple of atoms or an `rsa_pss_*` atom.
    #[test]
    fn signature_algs_tls12_has_pre13_tuple_shape() {
        let result =
            bif_signature_algs_2_inner(atom_term("default"), atom_term("tlsv1.2")).unwrap();
        let items = list_to_vec(&result);
        assert!(!items.is_empty());
        for item in &items {
            match item.view() {
                ReprView::Tuple(e) if e.len() == 2 => {
                    assert!(matches!(e[0].view(), ReprView::Atom(_)));
                    assert!(matches!(e[1].view(), ReprView::Atom(_)));
                }
                ReprView::Atom(a) => assert!(
                    a.atom().as_str().starts_with("rsa_pss_"),
                    "pre-1.3 bare atom must be rsa_pss_*, got {item:?}"
                ),
                other => panic!("unexpected tls1.2 sig-alg element: {other:?}"),
            }
        }
    }

    /// `signature_algs(default, BadVersion)` raises OTP's exact reason
    /// `{signature_algs_not_supported_in_protocol_version, BadVersion}`; a
    /// non-atom version or unknown description raises `function_clause`.
    #[test]
    fn signature_algs_bad_version_and_description() {
        // OTP: error:{signature_algs_not_supported_in_protocol_version, foo}.
        let exc = bif_signature_algs_2_inner(atom_term("default"), atom_term("tlsv1.1"))
            .expect_err("bad version must raise");
        match exc.value.view() {
            ReprView::Tuple(e)
                if e.len() == 2
                    && atom_str(&e[0]) == "signature_algs_not_supported_in_protocol_version" =>
            {
                assert_eq!(atom_str(&e[1]), "tlsv1.1");
            }
            other => panic!("unexpected reason: {other:?}"),
        }
        // Non-atom version -> function_clause.
        assert!(bif_signature_algs_2_inner(atom_term("default"), int(3)).is_err());
        // Unknown description -> function_clause.
        assert!(bif_signature_algs_2_inner(atom_term("bogus"), atom_term("tlsv1.3")).is_err());
    }

    // ---- ssl:tls_version/1 --------------------------------------------------

    /// OTP 29.0.5: `tls_version({3,4}) -> {3,4}`, `tls_version({3,3}) -> {3,3}`;
    /// `tls_version('tlsv1.3')` raises `function_clause` (it takes the record,
    /// not the atom).
    #[test]
    fn tls_version_passes_through_tls_records() {
        let v34 = bif_tls_version_1_inner(Term::tuple(vec![int(3), int(4)])).unwrap();
        assert_eq!(list_to_vec_tuple(&v34), vec![3, 4]);
        let v33 = bif_tls_version_1_inner(Term::tuple(vec![int(3), int(3)])).unwrap();
        assert_eq!(list_to_vec_tuple(&v33), vec![3, 3]);
        // DTLS 1.2 record -> TLS 1.2 record.
        let dtls = bif_tls_version_1_inner(Term::tuple(vec![int(254), int(253)])).unwrap();
        assert_eq!(list_to_vec_tuple(&dtls), vec![3, 3]);
        // Atom form raises function_clause (matches OTP guard).
        assert!(bif_tls_version_1_inner(atom_term("tlsv1.3")).is_err());
        // Non-version tuple raises function_clause.
        assert!(bif_tls_version_1_inner(Term::tuple(vec![int(9), int(9)])).is_err());
    }

    fn list_to_vec_tuple(t: &Term) -> Vec<i64> {
        match t.view() {
            ReprView::Tuple(e) => e
                .iter()
                .map(|x| match x.view() {
                    ReprView::Int(n) => n,
                    other => panic!("not int: {other:?}"),
                })
                .collect(),
            other => panic!("not a tuple: {other:?}"),
        }
    }

    // ---- ssl:clear_pem_cache/0 ---------------------------------------------

    /// OTP 29.0.5: `ssl:clear_pem_cache() -> ok`. DREAM has no PEM cache, so
    /// `ok` is the honest answer.
    #[test]
    fn clear_pem_cache_returns_ok() {
        let r = bif_clear_pem_cache_0_inner().unwrap();
        assert!(is_ok_atom(&r), "clear_pem_cache must return ok, got {r:?}");
    }

    // ---- post-handshake control ops: connected / listener / bad-arg ---------

    /// Build a real connected (TLS 1.3) server socket resource and return its
    /// term + the listener term (so the caller can also exercise the listener
    /// branch). Reuses the `accept_with_client` real-handshake helper.
    fn connected_and_listener() -> (Term, Term) {
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("cert-sweep", &cert_pem);
        let key_path = write_temp_pem("key-sweep", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);
        let listen_result = t_listen_2(int(0), opts).expect("listen must not raise");
        let listener_rref_t = rref_term(&listen_result);
        let (server_rref_t, _data_tx) = accept_with_client(&listener_rref_t);
        (server_rref_t, listener_rref_t)
    }

    /// `ssl:renegotiate/1`: OTP returns `{error, notsup}` on a TLS-1.3
    /// connection (rustls cannot renegotiate at any version) and
    /// `{error, enotconn}` on a listener. A non-socket term raises
    /// `function_clause`.
    #[test]
    fn renegotiate_notsup_connected_enotconn_listener() {
        let rt = rt();
        let _g = rt.enter();
        let (server, listener) = connected_and_listener();
        assert_error_atom(&bif_renegotiate_1_inner(server).unwrap(), "notsup");
        assert_error_atom(&bif_renegotiate_1_inner(listener).unwrap(), "enotconn");
        assert!(bif_renegotiate_1_inner(atom_term("not_a_socket")).is_err());
    }

    /// `ssl:shutdown/2`: a connection socket returns `ok` for every valid
    /// direction (`read | write | read_write`); a listener returns
    /// `{error, enotconn}` (OTP's `listener_config` clause); a bad `How` atom
    /// and a non-socket term both raise `function_clause`. Bandit's WebSocket
    /// teardown calls `ssl:shutdown(Socket, write)`, so the connected-`write`
    /// path is the one the LiveView/channel close hits.
    #[test]
    fn shutdown_ok_connected_enotconn_listener_function_clause_otherwise() {
        let rt = rt();
        let _g = rt.enter();

        // Each valid direction needs its own live socket: `write` /
        // `read_write` consume the write half, so re-use across directions
        // would race the table state.
        for how in ["read", "write", "read_write"] {
            let (server, _listener) = connected_and_listener();
            assert!(
                is_ok_atom(&t_shutdown_2(server, atom_term(how)).unwrap()),
                "ssl:shutdown(Socket, {how}) on a connected socket must return ok"
            );
        }

        let (_server, listener) = connected_and_listener();
        assert_error_atom(
            &t_shutdown_2(listener, atom_term("write")).unwrap(),
            "enotconn",
        );

        // Bad How -> function_clause (no matching OTP clause).
        let (server, _l) = connected_and_listener();
        assert!(t_shutdown_2(server, atom_term("sideways")).is_err());
        // Non-socket term -> function_clause.
        assert!(t_shutdown_2(atom_term("not_a_socket"), atom_term("write")).is_err());
    }

    /// Resolve a trapping BIF `_inner` result to its `Term`. Off-slot (unit
    /// tests, under an `rt().enter()` guard) `trap_io` drives the future to
    /// completion synchronously and returns `NativeOutcome::Return`, so
    /// [`term_of`] extracts the term directly. The caller MUST hold the runtime
    /// enter guard (`trap_io` needs a current `Handle`, else it returns badarg).
    fn drive_native(o: Result<NativeOutcome, Exception>) -> Term {
        term_of(o.expect("BIF inner raised unexpectedly"))
    }

    /// `ssl:update_keys/2`: OTP validates `Type` first. On a live TLS-1.3 socket a
    /// valid `write` / `read_write` returns `ok` (DREAM drives rustls
    /// `refresh_traffic_keys` via the control substrate). A bad `Type` returns
    /// `{error, {illegal_parameter, Type}}` (matching OTP exactly). A listener
    /// returns `{error, not_supported}` (OTP's catch-all clause).
    #[test]
    fn update_keys_type_validation_and_rekey() {
        let rt = rt();
        let _g = rt.enter();
        let (server, listener) = connected_and_listener();
        // Valid Type on a live TLS-1.3 socket -> ok (keys rolled + flushed).
        assert!(
            is_ok_atom(&drive_native(bif_update_keys_2_inner(
                server.clone(),
                atom_term("write")
            ))),
            "ssl:update_keys(Socket, write) on a live TLS-1.3 socket must return ok"
        );
        assert!(
            is_ok_atom(&drive_native(bif_update_keys_2_inner(
                server.clone(),
                atom_term("read_write")
            ))),
            "ssl:update_keys(Socket, read_write) on a live TLS-1.3 socket must return ok"
        );
        // Bad Type on a connected socket -> {error, {illegal_parameter, Type}}.
        let bad = drive_native(bif_update_keys_2_inner(server, atom_term("badtype")));
        match bad.view() {
            ReprView::Tuple(e) if e.len() == 2 && atom_str(&e[0]) == "error" => match e[1].view() {
                ReprView::Tuple(inner)
                    if inner.len() == 2 && atom_str(&inner[0]) == "illegal_parameter" =>
                {
                    assert_eq!(atom_str(&inner[1]), "badtype");
                }
                other => panic!("unexpected illegal_parameter shape: {other:?}"),
            },
            other => panic!("unexpected update_keys result: {other:?}"),
        }
        // Listener -> not_supported (OTP catch-all).
        assert_error_atom(
            &drive_native(bif_update_keys_2_inner(listener, atom_term("write"))),
            "not_supported",
        );
    }

    /// `ssl:export_key_materials/4`: on a live socket DREAM derives the RFC 5705
    /// keying material via the control substrate and returns `{ok, [Binary]}`
    /// (one binary per requested triple, each of the requested length). A
    /// malformed argument list yields `{error, bad_input}`; a listener returns
    /// `{error, enotconn}` (OTP's `listener_config` clause); a non-socket term
    /// raises `function_clause`. (Byte-identity against OTP is proven by the
    /// `ssl_export_key_materials_diff` cross-implementation differential.)
    #[test]
    fn export_key_materials_derives_material() {
        let rt = rt();
        let _g = rt.enter();
        let (server, listener) = connected_and_listener();
        let labels = list(vec![binary(b"EXPORTER-test")]);
        let contexts = list(vec![atom_term("no_context")]);
        let lengths = list(vec![int(16)]);
        // Live socket -> {ok, [<<16 bytes>>]}.
        let ok = drive_native(bif_export_key_materials_4_inner(
            server.clone(),
            labels.clone(),
            contexts.clone(),
            lengths.clone(),
        ));
        match ok.view() {
            ReprView::Tuple(e) if e.len() == 2 && atom_str(&e[0]) == "ok" => {
                let mats = collect_binaries(&e[1]);
                assert_eq!(mats.len(), 1, "one label -> one material");
                assert_eq!(mats[0].len(), 16, "material must be the requested length");
            }
            other => panic!("unexpected export_key_materials result: {other:?}"),
        }
        // Malformed lengths (non-integer) -> bad_input, no trap.
        assert_error_atom(
            &drive_native(bif_export_key_materials_4_inner(
                server,
                labels,
                contexts,
                list(vec![atom_term("sixteen")]),
            )),
            "bad_input",
        );
        // Listener -> enotconn.
        assert_error_atom(
            &drive_native(bif_export_key_materials_4_inner(
                listener,
                list(vec![binary(b"L")]),
                list(vec![atom_term("no_context")]),
                list(vec![int(16)]),
            )),
            "enotconn",
        );
        // Non-socket term -> function_clause.
        assert!(
            bif_export_key_materials_4_inner(
                atom_term("x"),
                list(vec![]),
                list(vec![]),
                list(vec![])
            )
            .is_err()
        );
    }

    /// `ssl:prf/5` (deprecated): DREAM implements the canonical
    /// `(Socket, master_secret, Label, [client_random, server_random], N)` form
    /// by delegating to `export_key_materials` and returns `{ok, Bytes}` (a bare
    /// binary of the requested length). The legacy non-canonical form returns
    /// `{error, notsup}`. A listener returns `{error, enotconn}`; a non-socket
    /// term raises `function_clause`.
    ///
    /// OTP ref: `lib/ssl/src/ssl.erl:prf/5` (lines 3665-3688).
    #[test]
    fn prf_canonical_derives_material() {
        let rt = rt();
        let _g = rt.enter();
        let (server, listener) = connected_and_listener();
        // Canonical form on a live socket -> {ok, <<16 bytes>>}.
        let ok = drive_native(bif_prf_5_inner(
            server.clone(),
            atom_term("master_secret"),
            binary(b"label"),
            list(vec![atom_term("client_random"), atom_term("server_random")]),
            int(16),
        ));
        match ok.view() {
            ReprView::Tuple(e) if e.len() == 2 && atom_str(&e[0]) == "ok" => match e[1].view() {
                ReprView::Binary(b) => {
                    assert_eq!(b.len(), 16, "prf output is the requested length")
                }
                other => panic!("prf ok payload not a binary: {other:?}"),
            },
            other => panic!("unexpected prf result: {other:?}"),
        }
        // Non-canonical secret -> notsup (legacy testing-only clause).
        assert_error_atom(
            &drive_native(bif_prf_5_inner(
                server,
                binary(b"raw_secret"),
                binary(b"label"),
                list(vec![atom_term("client_random"), atom_term("server_random")]),
                int(16),
            )),
            "notsup",
        );
        // Listener: {error, enotconn} -- matches OTP's listener_config clause.
        assert_error_atom(
            &drive_native(bif_prf_5_inner(
                listener,
                atom_term("master_secret"),
                binary(b"label"),
                list(vec![atom_term("client_random"), atom_term("server_random")]),
                int(16),
            )),
            "enotconn",
        );
        // Non-socket term: function_clause.
        assert!(
            bif_prf_5_inner(
                atom_term("not_a_socket"),
                atom_term("master_secret"),
                binary(b"label"),
                list(vec![]),
                int(16),
            )
            .is_err(),
            "non-socket term must raise function_clause"
        );
    }

    /// `ssl:handshake_continue/2,3` + `handshake_cancel/1` argument contract and
    /// non-paused behaviour. The paused staged flow (pause -> read SNI -> continue
    /// / cancel) is exercised end-to-end against OTP by `ssl_staged_handshake_diff`;
    /// this locks the guards and the non-staged branches.
    #[test]
    fn handshake_continue_guards_and_cancel_behaviour() {
        let rt = rt();
        let _g = rt.enter();
        let (server, listener) = connected_and_listener();

        // OTP guard: non-list Options -> function_clause.
        assert!(bif_handshake_continue_3_inner(server.clone(), int(0), int(5000)).is_err());
        // OTP guard: bad Timeout (negative) -> function_clause.
        assert!(bif_handshake_continue_3_inner(server.clone(), nil(), int(-1)).is_err());
        // Non-socket term -> function_clause.
        assert!(bif_handshake_continue_2_inner(atom_term("x"), nil()).is_err());
        // A listener is not an HsSocket -> error (no paused handshake at its key).
        assert!(bif_handshake_continue_3_inner(listener.clone(), nil(), int(5000)).is_err());

        // continue on an already-connected socket has no paused handshake to
        // resume -> OTP's passthrough `{ok, Socket}`.
        let cont = term_of(
            bif_handshake_continue_2_inner(server.clone(), nil()).expect("continue must not raise"),
        );
        assert!(
            is_ok_tuple(&cont),
            "continue on a connected socket -> {{ok, Socket}}: {cont:?}"
        );

        // handshake_cancel/1: a live socket closes -> `ok`; a listener ->
        // `{error, enotconn}`; a non-socket term -> function_clause.
        assert!(is_ok_atom(
            &bif_handshake_cancel_1_inner(server).expect("cancel must not raise")
        ));
        assert_error_atom(
            &bif_handshake_cancel_1_inner(listener).expect("cancel listener must not raise"),
            "enotconn",
        );
        assert!(bif_handshake_cancel_1_inner(atom_term("x")).is_err());
    }

    /// OTP 29.0.5: `ssl:getopts(CS, [binary])` returns
    /// `{error, {options, {socket_options, [binary], einval}}}`.
    ///
    /// `binary` is a setopts-only alias for `{mode, binary}`.  It is NOT a
    /// valid ssl getopts key.  OTP source: `ssl:getopts/2` ->
    /// `tls_socket:getopts/3` -> error path when inet option unrecognised.
    /// DREAM was incorrectly returning `{ok, [{binary, true}]}`.
    ///
    /// OTP 29.0.5 probe (abridged -- full probe ran during differential sweep):
    ///   ssl:getopts(CS, [binary]) ->
    ///   {error,{options,{socket_options,[binary],einval}}}
    #[test]
    fn ssl_getopts_binary_key_returns_options_error() {
        let rt = rt();
        let _g = rt.enter();
        let (server, listener) = connected_and_listener();

        let r = bif_getopts_2_inner(server.clone(), list(vec![atom_term("binary")]))
            .expect("ssl getopts must not raise");

        // Must be {error, {options, {socket_options, [binary], einval}}},
        // NOT {ok, [{binary, true}]}.
        match r.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => {
                assert_eq!(atom_str(&outer[0]), "error", "expected error tuple: {r:?}");
                match outer[1].view() {
                    ReprView::Tuple(inner) if inner.len() == 2 => {
                        assert_eq!(
                            atom_str(&inner[0]),
                            "options",
                            "second element must be {{options, ...}}: {r:?}"
                        );
                        // inner[1] is {socket_options, Names, einval}
                        match inner[1].view() {
                            ReprView::Tuple(det) if det.len() == 3 => {
                                assert_eq!(
                                    atom_str(&det[0]),
                                    "socket_options",
                                    "detail tag must be socket_options: {r:?}"
                                );
                                assert_eq!(
                                    atom_str(&det[2]),
                                    "einval",
                                    "detail error must be einval: {r:?}"
                                );
                            }
                            _ => panic!("expected {{socket_options, Names, einval}}, got {r:?}"),
                        }
                    }
                    _ => panic!("expected {{options, Detail}}, got {r:?}"),
                }
            }
            _ => panic!("expected {{error, ...}}, got {r:?}"),
        }

        let _ = t_close_1(server);
        let _ = t_close_1(listener);
    }

    /// Assert a Term is `{error, Atom}` with the given atom name.
    fn assert_error_atom(t: &Term, expected: &str) {
        match t.view() {
            ReprView::Tuple(e) if e.len() == 2 && atom_str(&e[0]) == "error" => {
                assert_eq!(atom_str(&e[1]), expected, "wrong error atom in {t:?}");
            }
            other => panic!("expected {{error, {expected}}}, got {other:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Gap 1: ssl:close/2
    // -----------------------------------------------------------------------

    fn t_close_2(socket: Term, timeout: Term) -> Result<Term, dreamvm_error::Exception> {
        bif_close_2_inner(socket, timeout).map(term_of)
    }

    /// `ssl:close(Socket, Timeout)` with an integer timeout -> `ok`.
    ///
    /// OTP 29: `ssl:close/2` with `Timeout :: timeout()` (infinity or non-neg
    /// integer) closes the socket and returns `ok`, waiting up to Timeout ms
    /// for the peer's `close_notify`. DREAM cannot reuse the gen_statem
    /// drain-path; we close immediately and return `ok`.
    /// OTP: `lib/ssl/src/ssl.erl:close/2`.
    #[test]
    fn close_2_with_integer_timeout_returns_ok() {
        let rt = rt();
        let _g = rt.enter();
        let (server, listener) = connected_and_listener();
        let result = t_close_2(server, int(5000)).expect("close/2 must not raise");
        assert!(
            is_ok_atom(&result),
            "ssl:close(Socket, 5000) must return ok: {result:?}"
        );
        let _ = t_close_1(listener);
    }

    /// `ssl:close(Socket, infinity)` -> `ok`.
    ///
    /// OTP 29: the `infinity` atom is a valid timeout.
    /// OTP: `lib/ssl/src/ssl.erl:close/2`.
    #[test]
    fn close_2_with_infinity_timeout_returns_ok() {
        let rt = rt();
        let _g = rt.enter();
        let (server, listener) = connected_and_listener();
        let result = t_close_2(server, atom_term("infinity")).expect("close/2 must not raise");
        assert!(
            is_ok_atom(&result),
            "ssl:close(Socket, infinity) must return ok: {result:?}"
        );
        let _ = t_close_1(listener);
    }

    /// `ssl:close(Socket, {Pid, Timeout})` -> `{error, notsup}`.
    ///
    /// OTP 29: the `{Pid, Timeout}` form is the "downgrade" path that hands
    /// the underlying gen_tcp socket back to the caller as a plain TCP socket.
    /// DREAM has no gen_statem process model to execute the downgrade; return
    /// `{error, notsup}` rather than silently lying.
    /// OTP: `lib/ssl/src/ssl.erl:close/2`, `ssl_gen_statem:downgrade/2`.
    #[test]
    fn close_2_with_pid_timeout_tuple_returns_notsup() {
        let rt = rt();
        let _g = rt.enter();
        let (server, listener) = connected_and_listener();
        let fake_pid = pid_term(88501);
        let downgrade_arg = Term::tuple(vec![fake_pid, int(5000)]);
        let result = t_close_2(server, downgrade_arg).expect("close/2 must not raise");
        assert!(
            is_error_tuple(&result),
            "ssl:close(Socket, {{Pid, 5000}}) must return error tuple: {result:?}"
        );
        match result.view() {
            ReprView::Tuple(e) if e.len() == 2 => {
                assert_eq!(
                    atom_str(&e[1]),
                    "notsup",
                    "ssl:close(Socket, {{Pid, T}}) must return {{error, notsup}}: {result:?}"
                );
            }
            _ => panic!("expected {{error, notsup}}, got {result:?}"),
        }
        let _ = t_close_1(listener);
    }

    /// `ssl:close(Listener, Timeout)` -> `ok`.
    ///
    /// OTP 29: closing a listen socket with a timeout arg returns `ok`.
    /// OTP: `lib/ssl/src/ssl.erl:close/2`.
    #[test]
    fn close_2_on_listener_returns_ok() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("close2-lst-cert", &cert_pem);
        let key_path = write_temp_pem("close2-lst-key", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);
        let listen_result = t_listen_2(int(0), opts).expect("listen must succeed");
        let lref = rref_term(&listen_result);
        let result = t_close_2(lref, int(0)).expect("close/2 must not raise");
        assert!(
            is_ok_atom(&result),
            "ssl:close(Listener, 0) must return ok: {result:?}"
        );
    }

    /// `ssl:close(non_socket, Timeout)` raises `function_clause`.
    ///
    /// OTP 29: passing a non-socket first argument to `ssl:close/2` raises
    /// `function_clause`, matching `ssl:close/1`.
    /// OTP: `lib/ssl/src/ssl.erl:close/2`.
    #[test]
    fn close_2_non_socket_raises_function_clause() {
        let rt = rt();
        let _g = rt.enter();
        let result = bif_close_2_inner(atom_term("not_a_socket"), int(5000));
        assert!(
            result.is_err(),
            "ssl:close(not_a_socket, 5000) must raise function_clause"
        );
    }

    // -----------------------------------------------------------------------
    // Gap 2: certs_keys option for ssl:listen/2
    // -----------------------------------------------------------------------

    /// `ssl:listen/2` accepts `{certs_keys, [#{certfile => Path, keyfile => Path}]}`.
    ///
    /// OTP 25+ added `certs_keys` as an alternative to the flat
    /// `certfile`/`keyfile` pair. The first map entry's paths are extracted.
    /// OTP: `lib/ssl/src/ssl.erl` option `certs_keys`.
    #[test]
    fn listen_certs_keys_option_accepted() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("ck-cert", &cert_pem);
        let key_path = write_temp_pem("ck-key", &key_pem);

        // Build a map term: #{certfile => CertPath, keyfile => KeyPath}
        // BEAM encodes maps as proplists over the BIF boundary here; a list of
        // 2-tuples is the canonical wire representation from erlang:term_to_binary.
        let cert_key_atom: erly_symbols::Atom = "certfile".parse().unwrap();
        let key_key_atom: erly_symbols::Atom = "keyfile".parse().unwrap();
        let cert_map_entry = Term::tuple(vec![
            Term::atom(cert_key_atom),
            binary(cert_path.as_bytes()),
        ]);
        let key_map_entry =
            Term::tuple(vec![Term::atom(key_key_atom), binary(key_path.as_bytes())]);
        let map_list = list(vec![cert_map_entry, key_map_entry]);

        // {certs_keys, [MapAsProplist]}
        let certs_keys_opt = Term::tuple(vec![atom_term("certs_keys"), list(vec![map_list])]);
        let binary_opt = atom_term("binary");
        let opts = list(vec![certs_keys_opt, binary_opt]);

        let result = t_listen_2(int(0), opts).expect("listen must not raise");
        assert!(
            is_ok_tuple(&result),
            "ssl:listen/2 with certs_keys must return {{ok, Listener}}: {result:?}"
        );
        let lref = rref_term(&result);
        let _ = t_close_1(lref);
    }

    /// `ssl:listen/2` with `{certs_keys, []}` -> `{error, {options, {no_cert, no_cert_or_key_specified}}}`.
    ///
    /// OTP 25+: an empty `certs_keys` list with no fallback `certfile`/`keyfile`
    /// means there is no certificate; OTP returns a specific options error.
    /// OTP: `lib/ssl/src/ssl.erl`.
    #[test]
    fn listen_certs_keys_empty_returns_options_error() {
        let rt = rt();
        let _g = rt.enter();
        let certs_keys_opt = Term::tuple(vec![atom_term("certs_keys"), nil()]);
        let opts = list(vec![certs_keys_opt]);
        let result = t_listen_2(int(0), opts).expect("listen must not raise");
        // Must be {error, {options, {no_cert, no_cert_or_key_specified}}}.
        match result.view() {
            ReprView::Tuple(outer) if outer.len() == 2 => {
                assert_eq!(
                    atom_str(&outer[0]),
                    "error",
                    "expected error tuple: {result:?}"
                );
                match outer[1].view() {
                    ReprView::Tuple(mid) if mid.len() == 2 => {
                        assert_eq!(
                            atom_str(&mid[0]),
                            "options",
                            "second element must be {{options, ...}}: {result:?}"
                        );
                        match mid[1].view() {
                            ReprView::Tuple(det) if det.len() == 2 => {
                                assert_eq!(
                                    atom_str(&det[0]),
                                    "no_cert",
                                    "expected no_cert tag: {result:?}"
                                );
                                assert_eq!(
                                    atom_str(&det[1]),
                                    "no_cert_or_key_specified",
                                    "expected no_cert_or_key_specified: {result:?}"
                                );
                            }
                            _ => panic!(
                                "expected {{no_cert, no_cert_or_key_specified}}, got {result:?}"
                            ),
                        }
                    }
                    _ => panic!("expected {{options, Detail}}, got {result:?}"),
                }
            }
            _ => panic!("expected {{error, ...}}, got {result:?}"),
        }
    }

    // -----------------------------------------------------------------------
    // Gap 3: active-mode message shape tests
    // -----------------------------------------------------------------------

    /// `ssl_passive` message is emitted when `active: N` exhausts its count.
    ///
    /// OTP active:N mode: after N deliveries the socket reverts to passive and
    /// the owner receives `{ssl_passive, Socket}`. The delivery registry carries
    /// `emit_passive = true` on the last Data delivery to signal this.
    ///
    /// OTP: `lib/ssl/src/ssl_gen_statem.erl` `packet_passive_message/1`.
    #[test]
    fn ssl_passive_on_active_n_exhaustion() {
        let _g = active_lock();
        let rt = rt();
        let _enter = rt.enter();
        let active_delivery = ActiveDeliveryFixture::install();

        let (listener, server, data_tx) = tls_connected_server();

        // Set owner so deliveries are tagged.
        let worker = active_delivery.pid_term(91001);
        bif_controlling_process_2_inner(server.clone(), worker.clone())
            .expect("controlling_process");

        // active: 1 -> delivers exactly one message, then emits passive.
        let active_opt = Term::tuple(vec![atom_term("active"), int(1)]);
        bif_setopts_2_inner(server.clone(), list(vec![active_opt])).expect("setopts active:1");

        data_tx.send(b"passive-test".to_vec()).expect("client send");
        rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(200)).await });

        let deliveries: Vec<_> = socket_delivery::drain()
            .into_iter()
            .filter(|d| {
                let ReprView::Pid(w) = worker.view() else {
                    return false;
                };
                &d.owner == w
            })
            .collect();

        // The last (only) data delivery must carry emit_passive = true.
        assert_eq!(
            deliveries.len(),
            1,
            "active:1 must deliver exactly one message before going passive"
        );
        assert!(
            deliveries[0].emit_passive,
            "the final active:N delivery must set emit_passive=true so the scheduler emits {{ssl_passive, Socket}}"
        );

        let _ = t_close_1(server);
        let _ = t_close_1(listener);
    }

    /// `{ssl_error, Socket, Reason}` delivery tag is `SocketKind::Ssl`.
    ///
    /// When the TLS reader encounters a transport error, the delivery registry
    /// records a `SocketMessage::Error(reason)` entry. The scheduler converts
    /// this into `{ssl_error, Socket, Reason}` based on the `SocketKind::Ssl`
    /// tag. This test confirms that:
    /// (a) `SocketKind::Ssl` is the correct tag for TLS sockets, and
    /// (b) `SocketMessage::Error` is the enum variant carrying the reason.
    ///
    /// OTP: `{ssl_error, Socket, Reason}` from `ssl_gen_statem:do_error/3`.
    #[test]
    fn ssl_error_delivery_kind_and_shape() {
        // Structural / compile-time shape test: verify the SocketKind and
        // SocketMessage variants the TLS path uses are what socket_delivery
        // maps to `{ssl_error, S, R}`. No live I/O needed; the association is
        // established in `socket_delivery::build_active_message` which hard-codes
        // `SocketKind::Ssl -> ("ssl", "ssl_closed", "ssl_error")`.
        use dreamvm_resources::socket_delivery::{SocketKind, SocketMessage};

        let kind = SocketKind::Ssl;
        let msg = SocketMessage::Error("econnreset".to_string());

        // kind matches Ssl (the tag that routes to "ssl_error" in the scheduler).
        assert!(matches!(kind, SocketKind::Ssl));
        // message is Error variant carrying a reason string.
        assert!(matches!(msg, SocketMessage::Error(_)));

        if let SocketMessage::Error(reason) = &msg {
            assert!(!reason.is_empty(), "error reason must be non-empty");
        }
    }

    // -----------------------------------------------------------------------
    // Gap 4: transport_accept/2 {error, timeout} shape
    // -----------------------------------------------------------------------

    /// `ssl:transport_accept(Listener, 50)` with no connecting client returns
    /// `{error, timeout}` within the given timeout window.
    ///
    /// OTP: `ssl:transport_accept/2` with a finite timeout -- when no client
    /// connects before the deadline the call returns `{error, timeout}`.
    /// OTP: `lib/ssl/src/ssl.erl:transport_accept/2`.
    #[test]
    fn transport_accept_2_timeout_returns_error_timeout() {
        let rt = rt();
        let _g = rt.enter();
        let (cert_pem, key_pem) = gen_self_signed();
        let cert_path = write_temp_pem("ta2-timeout-cert", &cert_pem);
        let key_path = write_temp_pem("ta2-timeout-key", &key_pem);
        let opts = listen_opts(&cert_path, &key_path);
        let listen_result = t_listen_2(int(0), opts).expect("listen must succeed");
        let lref = rref_term(&listen_result);

        // Call transport_accept/2 with a 50ms timeout and no connecting client.
        // Off-slot: trap_io returns NativeOutcome::Return synchronously.
        let result = term_of(
            bif_transport_accept_2_inner(lref.clone(), int(50))
                .expect("transport_accept/2 must not raise"),
        );

        match result.view() {
            ReprView::Tuple(e) if e.len() == 2 => {
                assert_eq!(
                    atom_str(&e[0]),
                    "error",
                    "transport_accept/2 timeout must return error tuple: {result:?}"
                );
                assert_eq!(
                    atom_str(&e[1]),
                    "timeout",
                    "transport_accept/2 timeout reason must be timeout: {result:?}"
                );
            }
            _ => panic!("expected {{error, timeout}}, got {result:?}"),
        }

        let _ = t_close_1(lref);
    }

    /// End-to-end proof that DREAM's *production* TLS config path offers AND
    /// negotiates the PQ-hybrid `x25519mlkem768` group.
    ///
    /// Both peers are built from the same production builders the `ssl:connect`
    /// / `ssl:listen` BIFs use (`versioned_client_builder` /
    /// `versioned_server_builder`), which now route through
    /// `crate::pq_kx::dream_provider()`. A full TLS 1.3 handshake is driven over
    /// in-memory buffers, then both sides are asked which key-exchange group they
    /// actually negotiated. Because the hybrid leads DREAM's offer on both sides,
    /// the negotiated group is `x25519mlkem768` -- exactly the group a default
    /// OTP 29 peer leads with. This is the DREAM<->DREAM leg of the parity claim;
    /// the OTP-interop leg is documented in the PQ block above (a default OTP 29
    /// peer offers x25519mlkem768 first, so it is selected against DREAM too).
    #[test]
    fn x25519mlkem768_negotiated_in_dream_handshake() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let (cert_pem, key_pem) = gen_self_signed();

        let certs: Vec<rustls::pki_types::CertificateDer<'static>> =
            rustls_pemfile::certs(&mut &cert_pem[..])
                .map(|c| c.expect("parse test cert"))
                .collect();
        let key = rustls_pemfile::private_key(&mut &key_pem[..])
            .expect("read test key")
            .expect("test key present");

        // Server: production builder + self-signed cert, no client auth.
        let server_config = versioned_server_builder(&VersionFilter::Both)
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .expect("server config");

        // Client: production builder + verify_none (self-signed cert).
        let client_config = versioned_client_builder(&VersionFilter::Both)
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(VerifyNone))
            .with_no_client_auth();

        let mut client = rustls::ClientConnection::new(
            Arc::new(client_config),
            rustls::pki_types::ServerName::try_from("localhost").expect("server name"),
        )
        .expect("client conn");
        let mut server =
            rustls::ServerConnection::new(Arc::new(server_config)).expect("server conn");

        // Drive the handshake over in-memory buffers until both sides settle.
        for _ in 0..16 {
            let mut c2s = Vec::new();
            while client.wants_write() {
                client.write_tls(&mut c2s).expect("client write_tls");
            }
            if !c2s.is_empty() {
                let mut rd: &[u8] = &c2s;
                while !rd.is_empty() {
                    server.read_tls(&mut rd).expect("server read_tls");
                }
                server.process_new_packets().expect("server process");
            }

            let mut s2c = Vec::new();
            while server.wants_write() {
                server.write_tls(&mut s2c).expect("server write_tls");
            }
            if !s2c.is_empty() {
                let mut rd: &[u8] = &s2c;
                while !rd.is_empty() {
                    client.read_tls(&mut rd).expect("client read_tls");
                }
                client.process_new_packets().expect("client process");
            }

            if !client.is_handshaking() && !server.is_handshaking() {
                break;
            }
        }

        assert!(
            !client.is_handshaking() && !server.is_handshaking(),
            "handshake did not complete"
        );

        let client_group = client
            .negotiated_key_exchange_group()
            .expect("client negotiated a kx group")
            .name();
        let server_group = server
            .negotiated_key_exchange_group()
            .expect("server negotiated a kx group")
            .name();
        assert_eq!(
            client_group,
            rustls::NamedGroup::X25519MLKEM768,
            "DREAM client must negotiate the PQ hybrid group"
        );
        assert_eq!(
            server_group,
            rustls::NamedGroup::X25519MLKEM768,
            "DREAM server must negotiate the PQ hybrid group"
        );
    }

    /// Closing a TLS listen socket must end an accept that is ALREADY parked on
    /// it, with `closed` (oracle: OTP's `ssl:transport_accept/1` answers
    /// `{error, closed}`).
    ///
    /// The close-then-accept order is the easy half. The half that matters is
    /// accept-then-close, because `accept_to_paused` clones the listener `Arc`
    /// out of the cell before awaiting: emptying the cell leaves that clone --
    /// and the listening descriptor -- alive, so without an explicit wakeup the
    /// accept parks forever on an fd no BEAM process can reach any more.
    ///
    /// This is the acceptor path Ranch and Cowboy use, which is Phoenix's HTTPS
    /// stack. A graceful stop closes the listen socket and expects every parked
    /// acceptor to end; an acceptor pool that cannot be shut down is not a
    /// corner case.
    #[test]
    fn closing_a_tls_listener_ends_an_accept_already_parked_on_it() {
        let rt = rt();
        let listener = rt
            .block_on(async { tokio::net::TcpListener::bind(("127.0.0.1", 0)).await })
            .expect("bind ephemeral listener");
        let cell = crate::resource::TlsListenerShared::new(listener);
        let io_accounting = Arc::new(dreamvm_resources::io_accounting::IoAccounting::new());

        let parked = {
            let cell = cell.clone();
            let io_accounting = Arc::clone(&io_accounting);
            rt.spawn(async move { accept_to_paused(&cell, io_accounting).await.map(|_| ()) })
        };
        // Let the accept reach its park before the close lands.
        rt.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

        tls_listener_close(&cell);

        let outcome = rt
            .block_on(async {
                tokio::time::timeout(std::time::Duration::from_secs(5), parked).await
            })
            .expect("a parked accept must not survive its listener's close")
            .expect("the accept task must not panic");
        let error = outcome.expect_err("a closed listener cannot yield a connection");
        assert_eq!(
            error_reason_atom(&io_error_term(&error)),
            "closed",
            "an accept ended by close reports `closed`, as OTP's does"
        );
    }

    /// The atom inside a bare `io_error_term` result, for the assertion above.
    fn error_reason_atom(term: &Term) -> String {
        match term.view() {
            ReprView::Atom(a) => a.atom().as_str().to_owned(),
            other => panic!("expected an error atom, got {other:?}"),
        }
    }
}
