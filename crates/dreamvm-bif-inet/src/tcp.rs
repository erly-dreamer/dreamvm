//! BIF bodies for `gen_tcp:*` and `inet:*`.
//!
//! Each function implements the OTP-canonical semantics for its BIF.
//! I/O calls for genuinely-async operations (accept, recv, send, connect) use
//! `trap_io` to park the calling process and resume it when the future
//! completes. Sync-compatible operations (close, peer_addr, local_addr) are
//! synchronous, with no `block_on` or `run_blocking_io`. See `resource.rs`
//! for the design rationale.
//!
//! ## Return-value conventions
//!
//! All BIFs follow OTP's `{ok, Value} | {error, Reason}` convention.
//! Successful results publish `{ok, ...}` through the caller destination.
//! Failures publish `{error, ReasonAtom}` through the same result transaction.
//! Hard type errors (wrong term shape for a required argument) raise
//! `Exception::error(badarg)` matching OTP behaviour.
//!
//! ## Arc-clone bridging pattern
//!
//! `Resource<T>::with_value` gives a `&T` inside a closure boundary. Async
//! methods on `&T` produce futures that borrow `T`, which cannot escape the
//! closure. The fix: `ListenerState` and `SocketState` expose a sync
//! `clone_inner()` method that clones the inner `Arc<...>`. BIF callers
//! call `clone_inner()` inside `with_value`, then drive async or sync
//! operations on the cloned arc outside the closure.
//!
//! ## OTP BIF surface
//!
//! - `gen_tcp:listen/2`
//! - `gen_tcp:accept/1,2`
//! - `gen_tcp:connect/3,4`
//! - `gen_tcp:send/2`
//! - `gen_tcp:recv/2,3`
//! - `gen_tcp:shutdown/2`
//! - `gen_tcp:close/1`
//! - `inet:setopts/2`
//! - `inet:getopts/2`
//! - `inet:peername/1`
//! - `inet:sockname/1`
//! - `inet:port/1`

use std::cell::RefCell;
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::OnceLock;

use dreamvm_bif_traits::{
    BifArgs, ExceptionSpec, NativeBuild, NativeBuilt, NativeCall, NativeCallInstallRejection,
    RegionSetListVisit, RegionSetTermWalkControl, RegionSetTermWalkEdge, RegionSetTermWalkVisit,
    TermRef, TermRefListItem, TermRefWalkEvent,
};

use dreamvm_error::{ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
use dreamvm_resources::Resource;
use dreamvm_resources::async_bif;

use tokio::net::TcpListener;

use crate::atoms::{
    atom_badarg, atom_closed, atom_einval, atom_enotconn, atom_error, atom_no_runtime, atom_ok,
    atom_timeout,
};
use crate::classic_error::classic_error_atom;
use dreamvm_resources::socket_delivery::{self, ActiveMode, SocketKind};

use crate::http_parser::HttpParsed;

use crate::http_parser::{HttpUri, HttpVersion};

use crate::resource::{
    AcceptedStream, Endpoint, FrameMode, ListenerCell, ListenerKind, ListenerState, PacketMode,
    SocketInner, SocketState, listener_accept, listener_close, socket_close,
    socket_close_discarding, socket_local_addr, socket_peer_addr, socket_recv, socket_recv_framed,
    socket_recv_http, socket_set_broadcast, socket_set_dontroute, socket_set_ipv6_v6only,
    socket_set_keepalive, socket_set_keepcnt, socket_set_keepidle, socket_set_keepintvl,
    socket_set_linger, socket_set_nodelay, socket_set_nopush, socket_set_priority,
    socket_set_recbuf, socket_set_recvtclass, socket_set_recvtos, socket_set_recvttl,
    socket_set_reuseaddr, socket_set_sndbuf, socket_set_tclass, socket_set_tos, socket_set_ttl,
    socket_set_user_timeout, socket_shutdown, spawn_socket_reader,
};

use crate::trap::{InetTrapAdmission, InetTrapAdmissionError, trap_io_build};

// ---------------------------------------------------------------------------
// Per-VM TCP resource registry
// ---------------------------------------------------------------------------
//
// `ResourceRef` erases the concrete resource type. This registry keeps the
// typed `Resource<T>` owners needed to recover listener and socket state. Each
// VM owns one registry; accept/connect tasks capture its Arc before leaving the
// scheduler thread and register their completed sockets through that handle.
/// Live TCP listeners and connected sockets owned by one VM.
pub struct TcpRegistry {
    classic_membership: std::sync::OnceLock<(
        dreamvm_term::VmIdentityDomain,
        Arc<dyn dreamvm_resources::port_membership::SelectedPortMembership>,
    )>,
    classic_ports: StdMutex<
        HashMap<
            dreamvm_term::Port,
            (
                dreamvm_term::VmIdentityDomain,
                Option<crate::ClassicPortLocator>,
            ),
        >,
    >,
    listeners: StdMutex<HashMap<usize, Resource<ListenerState>>>,
    sockets: StdMutex<HashMap<usize, Resource<SocketState>>>,
}

impl TcpRegistry {
    /// Install the original canonical live observer once during VM assembly.
    ///
    /// # Panics
    /// Panics if the provider is rebound to another membership authority.
    #[doc(hidden)]
    pub fn bind_classic_membership(
        &self,
        domain: dreamvm_term::VmIdentityDomain,
        membership: Arc<dyn dreamvm_resources::port_membership::SelectedPortMembership>,
    ) {
        assert!(
            self.classic_membership.set((domain, membership)).is_ok(),
            "one provider binds one original canonical membership index"
        );
    }

    /// Classify an exact current-domain port using the original committed index.
    /// A live weak miss belongs to another port backend, not a closed socket.
    #[doc(hidden)]
    #[must_use]
    pub fn classic_port_is_live(&self, port: &dreamvm_term::Port) -> Option<bool> {
        let (domain, membership) = self.classic_membership.get()?;
        let id = port.local_parts(domain)?;
        Some(membership.is_live(id))
    }

    /// Reserve only derived lookup capacity for the canonical pending seat.
    /// The original seat owns rollback; this row is not port membership.
    ///
    /// # Errors
    /// Returns allocation, foreign identity or duplicate-seat refusal before effects.
    #[doc(hidden)]
    pub fn prepare_classic_locator(
        &self,
        port: dreamvm_term::Port,
        domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<(), crate::classic_birth::ClassicLocatorAdmissionFailure> {
        use crate::classic_birth::ClassicLocatorAdmissionFailure as Failure;
        if port.local_parts(domain).is_none() {
            return Err(Failure::ForeignIdentity);
        }
        let mut rows = self
            .classic_ports
            .lock()
            .expect("classic locator registry poisoned");
        if rows.contains_key(&port) {
            return Err(Failure::Occupied);
        }
        rows.try_reserve(1).map_err(|_| Failure::Allocation)?;
        rows.insert(port, (domain.clone(), None));
        Ok(())
    }

    /// Lend only the original admitted empty derived slot. Qualification and
    /// registry lock acquisition happen before the callback's lifecycle loan.
    ///
    /// # Errors
    /// Returns foreign identity or unavailable/occupied original row refusal.
    ///
    /// # Panics
    /// Panics on framework registry poisoning or a callback panic.
    #[doc(hidden)]
    pub fn with_prepared_classic_locator_publication<R>(
        &self,
        port: &dreamvm_term::Port,
        domain: &dreamvm_term::VmIdentityDomain,
        publish: impl FnOnce(crate::PreparedClassicLocatorPublication<'_>) -> R,
    ) -> Result<R, crate::ClassicLocatorAdmissionFailure> {
        use crate::ClassicLocatorAdmissionFailure as Failure;
        if port.local_parts(domain).is_none() {
            return Err(Failure::ForeignIdentity);
        }
        let mut rows = self
            .classic_ports
            .lock()
            .expect("classic locator registry poisoned");
        let Some((original_domain, slot)) = rows.get_mut(port) else {
            return Err(Failure::Occupied);
        };
        if !original_domain.same_vm(domain) {
            return Err(Failure::ForeignIdentity);
        }
        if slot.is_some() {
            return Err(Failure::Occupied);
        }
        let credit = crate::classic_birth::PreparedClassicLocatorPublication::new(slot);
        Ok(publish(credit))
    }

    /// Resolve a derived locator only after exact current-VM qualification.
    #[doc(hidden)]
    #[must_use]
    pub fn classic_resource(&self, port: &dreamvm_term::Port) -> Option<dreamvm_term::ResourceRef> {
        let rows = self
            .classic_ports
            .lock()
            .expect("classic locator registry poisoned");
        let (domain, locator) = rows.get(port)?;
        port.local_parts(domain)?;
        locator.as_ref()?.resolve(port)
    }

    /// Withdraw the derived row during original rollback or canonical close.
    /// The original seat or captured close retains `admitted_domain` from
    /// preeffect admission. This cleanup qualification remains valid after
    /// sealing; it does not admit lookup, publication or a new host operation.
    /// The returned weak source retires after the caller releases its loans.
    #[doc(hidden)]
    #[must_use]
    pub fn remove_classic_locator(
        &self,
        port: &dreamvm_term::Port,
        admitted_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Option<crate::ClassicPortLocator> {
        let mut rows = self
            .classic_ports
            .lock()
            .expect("classic locator registry poisoned");
        let (domain, _) = rows.get(port)?;
        if !domain.same_vm(admitted_domain) {
            return None;
        }
        rows.remove(port).and_then(|(_, locator)| locator)
    }
    /// Create an empty TCP registry for one VM.
    #[must_use]
    pub fn new() -> Self {
        Self {
            classic_membership: std::sync::OnceLock::new(),
            classic_ports: StdMutex::new(HashMap::new()),
            listeners: StdMutex::new(HashMap::new()),
            sockets: StdMutex::new(HashMap::new()),
        }
    }

    fn insert_listener(&self, key: usize, resource: Resource<ListenerState>) {
        self.listeners
            .lock()
            .expect("TCP listener registry poisoned")
            .insert(key, resource);
    }

    fn insert_socket(&self, key: usize, resource: Resource<SocketState>) {
        self.sockets
            .lock()
            .expect("TCP socket registry poisoned")
            .insert(key, resource);
    }

    fn listener(&self, key: usize) -> Option<Resource<ListenerState>> {
        self.listeners
            .lock()
            .expect("TCP listener registry poisoned")
            .get(&key)
            .cloned()
    }

    fn socket(&self, key: usize) -> Option<Resource<SocketState>> {
        self.sockets
            .lock()
            .expect("TCP socket registry poisoned")
            .get(&key)
            .cloned()
    }

    fn remove_listener(&self, key: usize) -> Option<Resource<ListenerState>> {
        self.listeners
            .lock()
            .expect("TCP listener registry poisoned")
            .remove(&key)
    }

    fn remove_socket(&self, key: usize) -> Option<Resource<SocketState>> {
        self.sockets
            .lock()
            .expect("TCP socket registry poisoned")
            .remove(&key)
    }
}

impl Default for TcpRegistry {
    fn default() -> Self {
        Self::new()
    }
}

thread_local! {
    static CURRENT_TCP_REGISTRY: RefCell<Option<Arc<TcpRegistry>>> = const { RefCell::new(None) };
    static STANDALONE_TCP_REGISTRY: Arc<TcpRegistry> = Arc::new(TcpRegistry::new());
}

/// Install the TCP registry for BIFs running on this scheduler thread.
pub fn set_current_tcp_registry(registry: Arc<TcpRegistry>) {
    CURRENT_TCP_REGISTRY.with(|current| *current.borrow_mut() = Some(registry));
}

/// Clear the scheduler thread's TCP registry.
pub fn clear_current_tcp_registry() {
    CURRENT_TCP_REGISTRY.with(|current| *current.borrow_mut() = None);
}

/// Snapshot the installed registry before a nested scheduler entry.
#[doc(hidden)]
pub fn snapshot_current_tcp_registry() -> Option<Arc<TcpRegistry>> {
    CURRENT_TCP_REGISTRY.with(|current| current.borrow().clone())
}

/// Resolve the scheduler-installed registry.
///
/// The per-thread standalone registry exists for direct BIF unit tests. Tokio
/// tasks must capture the VM's `Arc<TcpRegistry>` or a typed resource before
/// leaving scheduler context.
pub(crate) fn current_or_standalone_tcp_registry() -> Arc<TcpRegistry> {
    CURRENT_TCP_REGISTRY.with(|current| {
        current
            .borrow()
            .clone()
            .unwrap_or_else(|| STANDALONE_TCP_REGISTRY.with(Arc::clone))
    })
}

// Closed-handle classification.
//
// OTP keeps a closed socket's term valid: it is still `is_port/1`-true, so the
// `gen_tcp`/`inet`/`prim_inet` wrappers take their normal clause and the
// `erlang:port_control/3` on the dead port either raises (caught -> einval) or
// `inet_db:lookup_socket/1` misses (-> closed). The net effect a caller sees is
// an error-as-value, *not* a `badarg`/`function_clause` exception.
//
// DREAM hands sockets out as resource terms, not ports. After `close/1` removes
// the live-table entry, a plain lookup miss is indistinguishable from "never was
// a socket", so the affected BIFs fell through to `badarg`. To distinguish "was
// a socket, now closed" from "never a socket", the close paths flip the resource
// allocation's own closed flag via [`mark_closed`] (`ResourceRef::close`), and
// the query BIFs consult [`is_closed_handle`]. That check requires both the
// closed bit and a successful typed downcast to one of this crate's classic
// socket states; a closed foreign NIF resource is not an inet handle.
//
// This rides on the resource framework's per-allocation closed bit and erased
// allocation type rather than a global key set: there is no pointer-reuse
// hazard (both facts live in the term's own `Arc`, kept alive while the term is
// reachable) and no unbounded history (the allocation frees when the GC
// collects the last term reference).
//
// OTP source: `erts/preloaded/src/prim_inet.erl` `ctl_cmd/3`
// (`catch error:_ -> {error,einval}`); `lib/kernel/src/gen_tcp.erl` `send/2`,
// `recv/2`, `accept/1` (`inet_db:lookup_socket/1` miss -> `{error, closed}`).

/// Flip a closed TCP socket / listener / UDP resource's own closed flag.
///
/// Called from the close paths *after* the live-table entry has been removed and
/// the fd shut down. Marks the underlying allocation closed so a surviving term
/// (one still reachable from a process heap) is classified as a closed handle by
/// [`is_closed_handle`] rather than as a foreign resource.
pub(crate) fn mark_closed(rref: &dreamvm_term::ResourceRef) {
    rref.close();
}

/// Whether a resource ref is a classic inet socket allocation that has closed.
///
/// The generic resource closed bit is necessary but not sufficient: every NIF
/// resource uses it. Recovering one of the three concrete classic-socket
/// wrappers proves inet provenance without retaining a separate tombstone map.
fn is_closed_handle(rref: &dreamvm_term::ResourceRef) -> bool {
    rref.is_closed()
        && (Resource::<SocketState>::from_resource_ref(rref).is_ok()
            || Resource::<ListenerState>::from_resource_ref(rref).is_ok()
            || Resource::<crate::udp::UdpSocketState>::from_resource_ref(rref).is_ok())
}

/// `pub(crate)` view of [`is_closed_handle`] for `udp.rs`.
pub(crate) fn is_closed_handle_pub(rref: &dreamvm_term::ResourceRef) -> bool {
    is_closed_handle(rref)
}

/// Exact VM-local classic socket retained by a selected file transfer.
/// Live capabilities own the existing socket state, not a descriptor copy.
/// Closed typed allocations retain only the closed classification, so argument
/// and file-controller validation precede the socket's `einval` reply.
#[doc(hidden)]
pub struct SelectedClassicSendfileSocket(SelectedClassicSendfileHandle);

enum SelectedClassicSendfileHandle {
    Connected(Resource<SocketState>),
    Listener(Resource<ListenerState>),
    Datagram(Resource<crate::udp::UdpSocketState>),
    Closed,
}

/// Qualify a classic inet handle in the current VM's canonical registries.
#[doc(hidden)]
#[must_use]
pub fn select_classic_sendfile_socket(
    reference: &dreamvm_term::ResourceRef,
) -> Option<SelectedClassicSendfileSocket> {
    if let Some(socket) = lookup_socket(reference) {
        return Some(SelectedClassicSendfileSocket(
            SelectedClassicSendfileHandle::Connected(socket),
        ));
    }
    if let Some(listener) = lookup_listener(reference) {
        return Some(SelectedClassicSendfileSocket(
            SelectedClassicSendfileHandle::Listener(listener),
        ));
    }
    if let Some(socket) = crate::udp::lookup_udp(reference) {
        return Some(SelectedClassicSendfileSocket(
            SelectedClassicSendfileHandle::Datagram(socket),
        ));
    }
    // A closed allocation retains its own typed provenance. Do not downcast
    // an unregistered live allocation, which could belong to another VM.
    is_closed_handle(reference).then_some(SelectedClassicSendfileSocket(
        SelectedClassicSendfileHandle::Closed,
    ))
}

/// Classify an already-qualified original socket input for file transfer.
/// The caller retains its original socket root through terminal publication.
#[doc(hidden)]
#[must_use]
pub fn select_classic_sendfile_input(
    input: &crate::classic_port::SelectedSocketInput,
) -> Option<SelectedClassicSendfileSocket> {
    match input {
        crate::classic_port::SelectedSocketInput::Live { resource, .. } => {
            select_classic_sendfile_socket(resource)
        }
        crate::classic_port::SelectedSocketInput::ClosedPort(_) => Some(
            SelectedClassicSendfileSocket(SelectedClassicSendfileHandle::Closed),
        ),
        crate::classic_port::SelectedSocketInput::UnresolvedPort(_) => None,
    }
}

impl SelectedClassicSendfileSocket {
    /// Check the current controlling identity before transfer admission.
    ///
    /// # Errors
    /// Returns the canonical socket error without changing its owner.
    pub fn check_owner(&self, caller: &dreamvm_term::Pid) -> Result<(), erly_symbols::Atom> {
        let owned = match &self.0 {
            SelectedClassicSendfileHandle::Connected(socket) => {
                socket.with_value(|socket| socket.owner().as_ref() == Some(caller))
            }
            SelectedClassicSendfileHandle::Listener(listener) => {
                listener.with_value(|listener| listener.owner().as_ref() == Some(caller))
            }
            SelectedClassicSendfileHandle::Datagram(socket) => {
                socket.with_value(|socket| socket.owner().as_ref() == Some(caller))
            }
            SelectedClassicSendfileHandle::Closed => {
                return Err(erly_symbols::Atom::known("einval"));
            }
        };
        if !owned.map_err(|_| atom_closed())? {
            return Err(erly_symbols::Atom::known("not_owner"));
        }
        Ok(())
    }

    /// Validate transport kind after owner and offset/count validation.
    ///
    /// # Errors
    /// Returns the classic handle's native sendfile transport refusal.
    ///
    /// # Panics
    /// Panics if the socket's role mutex is poisoned.
    pub fn check_transport(&self) -> Result<(), erly_symbols::Atom> {
        match &self.0 {
            SelectedClassicSendfileHandle::Connected(socket) => {
                let inner = socket
                    .with_value(SocketState::clone_inner)
                    .map_err(|_| atom_closed())?;
                let connected = *inner.role.lock().expect("TCP role mutex poisoned")
                    == crate::resource::TcpRole::Connected;
                if connected {
                    Ok(())
                } else {
                    Err(atom_enotconn())
                }
            }
            SelectedClassicSendfileHandle::Listener(_) => {
                Err(erly_symbols::Atom::known("enotconn"))
            }
            SelectedClassicSendfileHandle::Datagram(_) => {
                Err(erly_symbols::Atom::known("exbadport"))
            }
            SelectedClassicSendfileHandle::Closed => Err(erly_symbols::Atom::known("einval")),
        }
    }

    /// Transfer an admitted raw-file source without changing its file offset.
    ///
    /// # Errors
    /// Returns the host transfer failure, timeout, closure or owner refusal.
    pub async fn transfer<F>(
        self,
        caller: dreamvm_term::Pid,
        range: (u64, u64),
        duplicate: F,
        workers: (
            Arc<dreamvm_resources::blocking_pool::BlockingPoolAccounting>,
            dreamvm_resources::blocking_pool::BlockingAdmission,
        ),
        bytes: Vec<u8>,
        cancellation: (
            dreamvm_resources::CancelToken,
            dreamvm_resources::CancelOnDrop,
        ),
    ) -> Result<u64, erly_symbols::Atom>
    where
        F: FnOnce() -> Result<std::fs::File, std::io::Error> + Send + 'static,
    {
        let (offset, count) = range;
        self.check_owner(&caller)?;
        if offset > i64::MAX as u64 || count > i64::MAX as u64 {
            return Err(erly_symbols::Atom::known("einval"));
        }
        self.check_transport()?;
        let SelectedClassicSendfileHandle::Connected(socket) = self.0 else {
            return Err(erly_symbols::Atom::known("einval"));
        };
        let (inner, timeout, close) = socket
            .with_value(|state| {
                (
                    state.clone_inner(),
                    state.send_timeout_ms(),
                    state.send_timeout_close(),
                )
            })
            .map_err(|_| atom_closed())?;
        let operation = crate::resource::socket_sendfile_selected(
            inner.clone(),
            offset,
            count,
            duplicate,
            workers,
            bytes,
            cancellation,
        );
        let result = match timeout {
            Some(ms) => {
                match tokio::time::timeout(std::time::Duration::from_millis(ms), operation).await {
                    Ok(result) => result,
                    Err(_) => {
                        if close {
                            socket_close(&inner);
                        }
                        return Err(atom_timeout());
                    }
                }
            }
            None => operation.await,
        };
        result.map_err(|error| {
            if error.get_ref().is_some_and(|source| {
                source.is::<crate::resource::ClassicSendfileWorkerUnavailable>()
            }) {
                erly_symbols::Atom::known("system_limit")
            } else {
                classic_error_atom(&error)
            }
        })
    }
}

pub(crate) struct ClassicTcpBirthPlan(ClassicTcpBirthKind);
#[allow(
    clippy::large_enum_variant,
    reason = "the dormant birth plan retains its original source without a new allocation"
)]
enum ClassicTcpBirthKind {
    Listen(SelectedTcpListenOptions),
    Connect {
        target: SelectedTcpConnectTarget,
        options: SelectedTcpListenOptions,
        meta: SelectedTcpAcceptMeta,
        timeout: Option<u64>,
    },
}

pub(crate) struct ClassicTcpBirthReady(ClassicTcpBirthResult);
enum ClassicTcpBirthResult {
    Connected(PreparedSelectedTcpAccept),
    Error(erly_symbols::Atom),
    Raise(ExceptionSpec),
}

impl ClassicTcpBirthReady {
    pub(crate) fn runtime(&self) -> Option<&tokio::runtime::Handle> {
        match &self.0 {
            ClassicTcpBirthResult::Connected(prepared) => Some(&prepared.handle),
            _ => None,
        }
    }
    pub(crate) fn resource(&self) -> Option<&dreamvm_term::ResourceRef> {
        match &self.0 {
            ClassicTcpBirthResult::Connected(value) => Some(&value.socket),
            _ => None,
        }
    }
    pub(crate) fn activate(self) {
        if let ClassicTcpBirthResult::Connected(value) = self.0 {
            value.activate();
        }
    }
    pub(crate) fn into_result(self) -> Result<Self, crate::classic_birth::ClassicBirthFailure> {
        match self.0 {
            ClassicTcpBirthResult::Error(value) => {
                Err(crate::classic_birth::ClassicBirthFailure::Error(value))
            }
            ClassicTcpBirthResult::Raise(value) => {
                Err(crate::classic_birth::ClassicBirthFailure::Raise(value))
            }
            _ => Ok(self),
        }
    }
}

impl ClassicTcpBirthPlan {
    pub(crate) async fn complete(
        self,
        context: crate::classic_birth::ClassicBirthContext,
        registry: Arc<TcpRegistry>,
    ) -> ClassicTcpBirthReady {
        match self.0 {
            ClassicTcpBirthKind::Listen(options) => {
                match prepare_canonical_tcp_listener(options, context, registry) {
                    Ok(ready) => ready,
                    Err(crate::ClassicBirthFailure::Error(reason)) => {
                        ClassicTcpBirthReady(ClassicTcpBirthResult::Error(reason))
                    }
                    Err(crate::ClassicBirthFailure::Raise(reason)) => {
                        ClassicTcpBirthReady(ClassicTcpBirthResult::Raise(reason))
                    }
                }
            }
            ClassicTcpBirthKind::Connect {
                target,
                options,
                mut meta,
                timeout,
            } => {
                meta.identity = context.identity;
                meta.activity = context.activity;
                let operation = selected_tcp_connect_attempt(target, &options);
                let io = match timeout {
                    None => operation.await,
                    Some(ms) => {
                        match tokio::time::timeout(std::time::Duration::from_millis(ms), operation)
                            .await
                        {
                            Ok(io) => io,
                            Err(_) => Err(ConnectError::Timeout),
                        }
                    }
                };
                match selected_tcp_connect_reply(io) {
                    SelectedTcpConnectReply::Error(value) => {
                        ClassicTcpBirthReady(ClassicTcpBirthResult::Error(value))
                    }
                    SelectedTcpConnectReply::ExitBadarg => ClassicTcpBirthReady(
                        ClassicTcpBirthResult::Raise(ExceptionSpec::ExitBadarg),
                    ),
                    SelectedTcpConnectReply::Stream(stream) => {
                        match selected_tcp_accept_completion(meta, Ok(stream)) {
                            SelectedTcpAcceptCompletion::Ready(value) => {
                                value
                                    .resource
                                    .as_ref()
                                    .expect("a fresh TCP birth retains its private resource")
                                    .with_value(|state| {
                                        state
                                            .inner()
                                            .tcp_callback
                                            .set_linger_zero(options.linger_zero())
                                    })
                                    .expect("a fresh TCP birth remains open");
                                ClassicTcpBirthReady(ClassicTcpBirthResult::Connected(value))
                            }
                            SelectedTcpAcceptCompletion::Error(value) if value == atom_einval() => {
                                ClassicTcpBirthReady(ClassicTcpBirthResult::Raise(
                                    ExceptionSpec::ExitBadarg,
                                ))
                            }
                            SelectedTcpAcceptCompletion::Error(value) => {
                                ClassicTcpBirthReady(ClassicTcpBirthResult::Error(value))
                            }
                        }
                    }
                }
            }
        }
    }
}

pub(crate) fn classic_tcp_listen_plan(
    args: BifArgs<'_>,
    family: crate::classic_birth::ClassicTcpFamily,
) -> Result<ClassicTcpBirthPlan, ExceptionSpec> {
    let port = args
        .with_term_ref(0, selected_tcp_listen_port)
        .map_err(|_| ExceptionSpec::RustPanic)??;
    let mut options = args
        .with_term_ref(1, |value| selected_tcp_listen_options(value, port))
        .map_err(|_| ExceptionSpec::RustPanic)??;
    // The wrapper already selected its backend and removed family options.
    options.family = Some(family);
    options.bind_address()?;
    Ok(ClassicTcpBirthPlan(ClassicTcpBirthKind::Listen(options)))
}

pub(crate) fn classic_tcp_connect_plan(
    args: BifArgs<'_>,
    arity: usize,
    family: crate::classic_birth::ClassicTcpFamily,
) -> Result<
    Option<(
        ClassicTcpBirthPlan,
        crate::classic_birth::ClassicBirthContext,
    )>,
    ExceptionSpec,
> {
    let shape = args
        .with_term_ref(0, |value| selected_tcp_projection(value.class()))
        .map_err(|_| ExceptionSpec::RustPanic)??;
    let (target, mut options, timeout) =
        if arity == 3 && matches!(shape, dreamvm_term::LexicalTermClass::Map { .. }) {
            let Some(address) = args
                .with_term_ref(0, selected_tcp_sockaddr_map)
                .map_err(|_| ExceptionSpec::RustPanic)??
            else {
                return Ok(None);
            };
            let options = args
                .with_term_ref(1, |value| selected_tcp_listen_options(value, 0))
                .map_err(|_| ExceptionSpec::RustPanic)??;
            let timeout = args
                .with_term_ref(2, selected_tcp_accept_timeout)
                .map_err(|_| ExceptionSpec::RustPanic)??;
            (
                SelectedTcpConnectTarget::SocketAddr(address),
                options,
                timeout,
            )
        } else {
            if arity == 3
                && !matches!(
                    shape,
                    dreamvm_term::LexicalTermClass::Tuple { .. }
                        | dreamvm_term::LexicalTermClass::ListCell
                        | dreamvm_term::LexicalTermClass::Nil
                        | dreamvm_term::LexicalTermClass::Atom
                )
            {
                return Ok(None);
            }
            // connect/4 validates timeout before its host and option arguments.
            let timeout = if arity == 4 {
                args.with_term_ref(3, selected_tcp_accept_timeout)
                    .map_err(|_| ExceptionSpec::RustPanic)??
            } else {
                None
            };
            let host = args
                .with_term_ref(0, selected_tcp_connect_host)
                .map_err(|_| ExceptionSpec::RustPanic)??;
            let port = args
                .with_term_ref(1, selected_tcp_listen_port)
                .map_err(|_| ExceptionSpec::RustPanic)??;
            let options = args
                .with_term_ref(2, |value| selected_tcp_listen_options(value, 0))
                .map_err(|_| ExceptionSpec::RustPanic)??;
            (SelectedTcpConnectTarget::Host(host, port), options, timeout)
        };
    options.family = Some(family);
    options.bind_address()?;
    let context = crate::classic_birth::ClassicBirthContext::capture()?;
    let meta = SelectedTcpAcceptMeta {
        activity: None,
        identity: None,
        deliveries: context.deliveries.clone(),
        registry: None,
        owner: context.owner.clone(),
        soft: options.soft.clone(),
        active: options.active,
        notify_passive: options.notify_passive,
        accounting: context.accounting.clone(),
        handle: context.handle.clone(),
    };
    Ok(Some((
        ClassicTcpBirthPlan(ClassicTcpBirthKind::Connect {
            target,
            options,
            meta,
            timeout,
        }),
        context,
    )))
}

#[cfg(test)]
fn register_listener_on(
    registry: &TcpRegistry,
    res: Resource<ListenerState>,
) -> (usize, dreamvm_term::ResourceRef) {
    let rref = res.as_resource_ref();
    let key = rref.as_ptr() as usize;
    registry.insert_listener(key, res);
    (key, rref)
}

#[cfg(test)]
pub(crate) fn test_register_listener_on(
    registry: &TcpRegistry,
    resource: Resource<ListenerState>,
) -> dreamvm_term::ResourceRef {
    register_listener_on(registry, resource).1
}

pub(crate) fn lookup_listener(rref: &dreamvm_term::ResourceRef) -> Option<Resource<ListenerState>> {
    if !rref.is_closed() {
        let resource = Resource::<ListenerState>::from_resource_ref(rref).ok();
        if let Some(resource) = resource {
            let port = resource
                .with_value(|state| state.classic_activity().map(|source| source.port().clone()))
                .ok()
                .flatten();
            if let Some(port) = port
                && crate::classic_port::current_classic_resource(&port)
                    .is_some_and(|current| current.ptr_eq(rref))
            {
                return Some(resource);
            }
        }
    }
    let key = rref.as_ptr() as usize;
    current_or_standalone_tcp_registry().listener(key)
}

pub(crate) fn lookup_socket(rref: &dreamvm_term::ResourceRef) -> Option<Resource<SocketState>> {
    if !rref.is_closed() {
        let resource = Resource::<SocketState>::from_resource_ref(rref).ok();
        if let Some(resource) = resource {
            let port = resource
                .with_value(|state| state.classic_activity().map(|source| source.port().clone()))
                .ok()
                .flatten();
            if let Some(port) = port
                && crate::classic_port::current_classic_resource(&port)
                    .is_some_and(|current| current.ptr_eq(rref))
            {
                return Some(resource);
            }
        }
    }
    let key = rref.as_ptr() as usize;
    current_or_standalone_tcp_registry().socket(key)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

enum TcpTrapReply {
    Atom(erly_symbols::Atom),
    Error(erly_symbols::Atom),
}

fn build_tcp_trap_reply(
    reply: TcpTrapReply,
    builder: &mut dreamvm_term::TermBuilder<'_>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    match reply {
        TcpTrapReply::Atom(atom) => crate::selected_build::atom_result(builder, atom),
        TcpTrapReply::Error(reason) => crate::selected_build::error_result(builder, reason),
    }
}

/// Map a TCP/UDP service name to its port number.
///
/// Parses `/etc/services` on first call and caches the result in a
/// `OnceLock<HashMap<String, u16>>`. Subsequent calls return from the cache
/// without touching the filesystem.
///
/// The `/etc/services` format is:
///   `<service-name>  <port>/<proto>  [aliases...]  [# comment]`
/// Lines beginning with `#` are comments; blank lines are ignored. Service
/// names are matched case-insensitively to match POSIX `getservbyname(3)`
/// behaviour.
///
/// If `/etc/services` cannot be read (e.g. a minimal container without it),
/// DREAM falls back to a short built-in table of well-known names so the common
/// cases (`http`, `https`, `ssh`) continue to work regardless.
///
/// OTP source: `inet_tcp:getserv/1`; `inet:getservbyname/2` (delegates to the
/// OS).
pub(crate) fn service_name_to_port(name: &str) -> Option<u16> {
    services_table().get(&name.to_ascii_lowercase()).copied()
}

/// Load (or return the cached) `/etc/services` lookup table.
///
/// Returns a `&HashMap<String, u16>` mapping lowercase service names to port
/// numbers. The table is built once on first access and then returned from the
/// `OnceLock` on every subsequent call -- O(1) after the first lookup.
fn services_table() -> &'static HashMap<String, u16> {
    static TABLE: OnceLock<HashMap<String, u16>> = OnceLock::new();
    TABLE.get_or_init(build_services_table)
}

/// Parse `/etc/services` into a `HashMap<String, u16>`.
///
/// Falls back to a small built-in table if the file is absent or unreadable.
/// Port aliases (the optional whitespace-separated names after the primary name
/// on each line) are also inserted so `domain` and `nameserver` both resolve
/// to 53. Only the first occurrence of a name wins; later duplicates (which
/// occur in real `/etc/services` for e.g. `ftp-data`) are silently ignored,
/// matching `getservbyname(3)` semantics.
fn build_services_table() -> HashMap<String, u16> {
    let mut table = HashMap::new();

    // Try the standard POSIX location first, then the common Linux fallback.
    // OTP's `inet_db` also checks `/etc/services` on Unix.
    // `OsStr`-safe reading avoids issues on paths that are not valid UTF-8
    // (extremely unlikely for `/etc/services`, but defensive).
    if let Ok(contents) = std::fs::read_to_string("/etc/services") {
        for line in contents.lines() {
            parse_services_line(line, &mut table);
        }
    }

    // If parsing yielded anything useful, return it.
    if !table.is_empty() {
        return table;
    }

    // Fallback: the names used by OTP's standard library and Phoenix.
    // Covers `http`, `https`, `ssh`, `smtp`, `ftp`, and the DNS service
    // names that appear in `inet_db` configuration and test fixtures.
    //
    // OTP source: `lib/kernel/src/inet.erl:getservbyname/2` ultimately
    // calls the OS `getservbyname(3)`, which returns these for any POSIX host.
    let fallback: &[(&str, u16)] = &[
        ("ftp-data", 20),
        ("ftp", 21),
        ("ssh", 22),
        ("telnet", 23),
        ("smtp", 25),
        ("domain", 53),
        ("nameserver", 53),
        ("http", 80),
        ("pop3", 110),
        ("imap", 143),
        ("https", 443),
        ("smtps", 465),
        ("submission", 587),
        ("imaps", 993),
        ("pop3s", 995),
    ];
    for (name, port) in fallback {
        table.insert((*name).to_owned(), *port);
    }
    table
}

/// Parse one line of `/etc/services` format and insert entries into `table`.
///
/// Format: `<name>  <port>/<proto>  [alias ...]  [# comment]`
/// Aliases resolve to the same port number as the primary name.
fn parse_services_line(line: &str, table: &mut HashMap<String, u16>) {
    // Strip comments.
    let line = line.split('#').next().unwrap_or("").trim();
    if line.is_empty() {
        return;
    }

    let mut parts = line.split_ascii_whitespace();

    // First token: service name.
    let service = match parts.next() {
        Some(s) => s,
        None => return,
    };

    // Second token: `<port>/<proto>`.
    let port_proto = match parts.next() {
        Some(s) => s,
        None => return,
    };
    let port: u16 = match port_proto.split('/').next().and_then(|p| p.parse().ok()) {
        Some(n) => n,
        None => return,
    };

    // Primary name: first occurrence wins.
    table.entry(service.to_ascii_lowercase()).or_insert(port);

    // Aliases: same rule -- first occurrence wins for each alias.
    for alias in parts {
        let alias_lc = alias.to_ascii_lowercase();
        table.entry(alias_lc).or_insert(port);
    }
}

// ---------------------------------------------------------------------------
// gen_tcp:listen/2
// ---------------------------------------------------------------------------

/// One owned kernel option from a connect option list.
///
/// A borrowed caller term cannot cross into the off-thread connect trap. This
/// compact plan preserves source order while carrying only host-owned values.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ConnectKernelOpt {
    NoDelay(bool),
    KeepAlive(bool),
    RecvBuffer(usize),
    SendBuffer(usize),
    ReuseAddr(bool),
    Linger(bool, u32),
    Tos(u32),
    Priority(i32),
    DontRoute(bool),
    Broadcast(bool),
    ReusePort(bool),
    Ipv6Only(bool),
    RecvTos(bool),
    RecvTclass(bool),
    RecvTtl(bool),
    NoPush(bool),
    Ttl(u32),
    Tclass(u32),
    KeepIdle(u32),
    KeepInterval(u32),
    KeepCount(u32),
    UserTimeout(u32),
    BindToDevice(Vec<u8>),
    Raw {
        level: i32,
        optname: i32,
        value: Vec<u8>,
    },
}

impl ConnectKernelOpt {
    /// `inet_drv.c::inet_set_opts` starts each option with `propagate = 0`
    /// and opts into a returned driver error only for these cases.
    pub(crate) fn propagates_setopt_error(&self) -> bool {
        matches!(
            self,
            Self::BindToDevice(_)
                | Self::Priority(_)
                | Self::Tos(_)
                | Self::Tclass(_)
                | Self::Ttl(_)
                | Self::RecvTos(_)
                | Self::RecvTclass(_)
                | Self::RecvTtl(_)
                | Self::Ipv6Only(_)
        )
    }

    pub(crate) fn apply_external(
        &self,
        fd: crate::socket_descriptor::Nonowning,
    ) -> std::io::Result<()> {
        let (level, option, value) = match self {
            Self::NoDelay(v) => (libc::IPPROTO_TCP, libc::TCP_NODELAY, i32::from(*v)),
            Self::KeepAlive(v) => (libc::SOL_SOCKET, libc::SO_KEEPALIVE, i32::from(*v)),
            Self::RecvBuffer(v) => (libc::SOL_SOCKET, libc::SO_RCVBUF, *v as i32),
            Self::SendBuffer(v) => (libc::SOL_SOCKET, libc::SO_SNDBUF, *v as i32),
            Self::ReuseAddr(v) => (libc::SOL_SOCKET, libc::SO_REUSEADDR, i32::from(*v)),
            Self::Linger(on, seconds) => {
                return crate::raw_sockopt::write_linger_ordinal(fd.0, *on, *seconds as i32);
            }
            Self::Tos(v) => {
                // Linux zeroes SO_PRIORITY when IP_TOS changes. OTP saves and
                // restores it (`setopt_prio_tos_trick`, inet_drv.c:6773-6820).
                #[cfg(any(target_os = "linux", target_os = "android"))]
                let priority = {
                    let mut bytes = [0u8; 4];
                    crate::raw_sockopt::raw_getsockopt_into_ordinal(
                        fd.0,
                        libc::SOL_SOCKET,
                        libc::SO_PRIORITY,
                        &mut bytes,
                    )
                    .ok()
                    .filter(|written| *written >= 4)
                    .map(|_| i32::from_ne_bytes(bytes))
                };
                fd.write_integer_option(libc::IPPROTO_IP, libc::IP_TOS, *v as i32)?;
                #[cfg(any(target_os = "linux", target_os = "android"))]
                if let Some(priority) = priority {
                    let _ = fd.write_integer_option(libc::SOL_SOCKET, libc::SO_PRIORITY, priority);
                }
                return Ok(());
            }
            Self::Priority(v) => {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                {
                    return fd.write_integer_option(libc::SOL_SOCKET, libc::SO_PRIORITY, *v);
                }
                #[cfg(not(any(target_os = "linux", target_os = "android")))]
                {
                    let _ = v;
                    return Ok(());
                }
            }
            Self::DontRoute(v) => (libc::SOL_SOCKET, libc::SO_DONTROUTE, i32::from(*v)),
            Self::Broadcast(v) => (libc::SOL_SOCKET, libc::SO_BROADCAST, i32::from(*v)),
            Self::ReusePort(v) => {
                #[cfg(not(any(
                    target_os = "solaris",
                    target_os = "illumos",
                    target_os = "cygwin"
                )))]
                {
                    return fd.write_integer_option(
                        libc::SOL_SOCKET,
                        libc::SO_REUSEPORT,
                        i32::from(*v),
                    );
                }
                #[cfg(any(target_os = "solaris", target_os = "illumos", target_os = "cygwin"))]
                {
                    let _ = v;
                    return Ok(());
                }
            }
            Self::Ipv6Only(v) => (libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, i32::from(*v)),
            Self::RecvTos(v) => (libc::IPPROTO_IP, libc::IP_RECVTOS, i32::from(*v)),
            Self::RecvTclass(v) => (libc::IPPROTO_IPV6, libc::IPV6_RECVTCLASS, i32::from(*v)),
            Self::RecvTtl(v) => (libc::IPPROTO_IP, libc::IP_RECVTTL, i32::from(*v)),
            Self::NoPush(v) => {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                {
                    return fd.write_integer_option(
                        libc::IPPROTO_TCP,
                        libc::TCP_CORK,
                        i32::from(*v),
                    );
                }
                #[cfg(any(target_os = "freebsd", target_os = "netbsd"))]
                {
                    return fd.write_integer_option(
                        libc::IPPROTO_TCP,
                        libc::TCP_NOPUSH,
                        i32::from(*v),
                    );
                }
                #[cfg(not(any(
                    target_os = "linux",
                    target_os = "android",
                    target_os = "freebsd",
                    target_os = "netbsd"
                )))]
                {
                    let _ = v;
                    return Ok(());
                }
            }
            Self::Ttl(v) => (libc::IPPROTO_IP, libc::IP_TTL, *v as i32),
            Self::Tclass(v) => (libc::IPPROTO_IPV6, libc::IPV6_TCLASS, *v as i32),
            Self::KeepIdle(v) => {
                #[cfg(target_vendor = "apple")]
                {
                    (libc::IPPROTO_TCP, libc::TCP_KEEPALIVE, *v as i32)
                }
                #[cfg(not(target_vendor = "apple"))]
                {
                    (libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, *v as i32)
                }
            }
            Self::KeepInterval(v) => (libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, *v as i32),
            Self::KeepCount(v) => (libc::IPPROTO_TCP, libc::TCP_KEEPCNT, *v as i32),
            Self::UserTimeout(v) => {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                {
                    return fd.write_integer_option(
                        libc::IPPROTO_TCP,
                        libc::TCP_USER_TIMEOUT,
                        *v as i32,
                    );
                }
                #[cfg(not(any(target_os = "linux", target_os = "android")))]
                {
                    let _ = v;
                    return Ok(());
                }
            }
            Self::BindToDevice(bytes) => {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                {
                    return crate::raw_sockopt::raw_setsockopt_ordinal(
                        fd.0,
                        libc::SOL_SOCKET,
                        libc::SO_BINDTODEVICE,
                        bytes,
                    );
                }
                #[cfg(not(any(target_os = "linux", target_os = "android")))]
                {
                    let _ = bytes;
                    return Err(std::io::ErrorKind::Unsupported.into());
                }
            }
            Self::Raw {
                level,
                optname,
                value,
            } => return crate::raw_sockopt::raw_setsockopt_ordinal(fd.0, *level, *optname, value),
        };
        fd.write_integer_option(level, option, value)
    }

    pub(crate) fn apply(&self, fd: impl std::os::fd::AsFd) -> Result<(), std::io::Error> {
        match self {
            Self::NoDelay(value) => socket_set_nodelay(fd, *value),
            Self::KeepAlive(value) => socket_set_keepalive(fd, *value),
            Self::RecvBuffer(value) => socket_set_recbuf(fd, *value),
            Self::SendBuffer(value) => socket_set_sndbuf(fd, *value),
            Self::ReuseAddr(value) => socket_set_reuseaddr(fd, *value),
            Self::Linger(on, seconds) => socket_set_linger(fd, *on, *seconds),
            Self::Tos(value) => socket_set_tos(fd, *value),
            Self::Priority(value) => socket_set_priority(fd, *value)?,
            Self::DontRoute(value) => socket_set_dontroute(fd, *value),
            Self::Broadcast(value) => socket_set_broadcast(fd, *value),
            Self::ReusePort(value) => crate::resource::socket_set_reuse_port(fd, *value),
            Self::Ipv6Only(value) => socket_set_ipv6_v6only(fd, *value)?,
            Self::RecvTos(value) => socket_set_recvtos(fd, *value),
            Self::RecvTclass(value) => socket_set_recvtclass(fd, *value),
            Self::RecvTtl(value) => socket_set_recvttl(fd, *value),
            Self::NoPush(value) => socket_set_nopush(fd, *value),
            Self::Ttl(value) => socket_set_ttl(fd, *value),
            Self::Tclass(value) => socket_set_tclass(fd, *value),
            Self::KeepIdle(value) => socket_set_keepidle(fd, *value),
            Self::KeepInterval(value) => socket_set_keepintvl(fd, *value),
            Self::KeepCount(value) => socket_set_keepcnt(fd, *value),
            Self::UserTimeout(value) => socket_set_user_timeout(fd, *value),
            Self::BindToDevice(bytes) => {
                #[cfg(any(target_os = "linux", target_os = "android"))]
                {
                    crate::raw_sockopt::raw_setsockopt(
                        fd,
                        libc::SOL_SOCKET,
                        libc::SO_BINDTODEVICE,
                        bytes,
                    )?;
                }
                #[cfg(not(any(target_os = "linux", target_os = "android")))]
                {
                    return Err(std::io::Error::from(std::io::ErrorKind::Unsupported));
                }
            }
            Self::Raw {
                level,
                optname,
                value,
            } => crate::raw_sockopt::raw_setsockopt(fd, *level, *optname, value)?,
        }
        Ok(())
    }
}

fn apply_connect_kernel_opts(
    plan: &[ConnectKernelOpt],
    fd: impl std::os::fd::AsFd + Copy,
) -> Result<(), std::io::Error> {
    for option in plan {
        option.apply(fd)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// gen_tcp:accept/1,2
// ---------------------------------------------------------------------------

fn selected_tcp_raise<'call>(
    call: &mut NativeCall<'call>,
    reason: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(reason)
        .expect("one selected TCP BIF installs at most one terminal")
}

fn selected_tcp_install_exception(failure: NativeCallInstallRejection) -> ExceptionSpec {
    match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            dreamvm_term::RegionSetTermBuildRejection::Allocation
            | dreamvm_term::RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    }
}

fn selected_tcp_projection<T>(
    result: Result<T, dreamvm_term::RegionSetTermProjectionRejection>,
) -> Result<T, ExceptionSpec> {
    result.map_err(|failure| match failure {
        dreamvm_term::RegionSetTermProjectionRejection::Allocation => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    })
}

fn selected_tcp_error<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reason: erly_symbols::Atom,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let error = builder.atom(atom_error())?;
        let reason = builder.atom(reason)?;
        let result = builder.tuple(&[error, reason])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_tcp_raise(call, selected_tcp_install_exception(failure)))
}

fn selected_tcp_socket_input(
    value: TermRef<'_>,
) -> Result<Option<crate::classic_port::SelectedSocketInput>, ExceptionSpec> {
    selected_tcp_projection(crate::classic_port::selected_socket_input(value))
}

fn selected_tcp_resource_arg(
    value: TermRef<'_>,
) -> Result<Option<dreamvm_term::ResourceRef>, ExceptionSpec> {
    selected_tcp_projection(value.retain_resource())
}

fn selected_tcp_field<R>(
    tuple: TermRef<'_>,
    index: usize,
    read: impl for<'field> FnOnce(TermRef<'field>) -> Result<R, ExceptionSpec>,
) -> Result<R, ExceptionSpec> {
    selected_tcp_projection(tuple.with_tuple_element(index, read))?
        .ok_or(ExceptionSpec::ExitBadarg)?
}

fn selected_tcp_atom(value: TermRef<'_>) -> Result<Option<erly_symbols::Atom>, ExceptionSpec> {
    selected_tcp_projection(value.as_atom())
}

fn selected_tcp_bool(value: TermRef<'_>) -> Result<bool, ExceptionSpec> {
    match selected_tcp_atom(value)?.as_ref().map(|atom| atom.as_str()) {
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        _ => Err(ExceptionSpec::ExitBadarg),
    }
}

fn selected_tcp_u32(value: TermRef<'_>) -> Result<u32, ExceptionSpec> {
    u32::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
        .map_err(|_| ExceptionSpec::ExitBadarg)
}

fn selected_tcp_bytes(value: TermRef<'_>) -> Result<Vec<u8>, ExceptionSpec> {
    if let Some(bytes) = selected_tcp_projection(value.as_binary_bytes())? {
        return Ok(bytes);
    }
    let mut bytes = Vec::new();
    let mut failure = None;
    let end = selected_tcp_projection(value.visit_list(usize::MAX, |item| {
        match item {
            TermRefListItem::Element(head) => match head.as_small() {
                Some(byte @ 0..=255) if bytes.try_reserve(1).is_ok() => bytes.push(byte as u8),
                Some(0..=255) => failure = Some(ExceptionSpec::SystemLimit),
                _ => failure = Some(ExceptionSpec::ExitBadarg),
            },
            TermRefListItem::ImproperTail(_) => failure = Some(ExceptionSpec::ExitBadarg),
        }
        failure.is_none()
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    if matches!(end, RegionSetListVisit::Proper { .. }) {
        Ok(bytes)
    } else {
        Err(ExceptionSpec::ExitBadarg)
    }
}

#[derive(Clone)]
enum SelectedTcpListenAddress {
    Any,
    Loopback,
    Ip(IpAddr),
    Unix(Vec<u8>),
}

fn selected_tcp_ip(value: TermRef<'_>) -> Result<SelectedTcpListenAddress, ExceptionSpec> {
    if let Some(atom) = selected_tcp_atom(value)? {
        return match atom.as_str() {
            "any" | "undefined" => Ok(SelectedTcpListenAddress::Any),
            "loopback" => Ok(SelectedTcpListenAddress::Loopback),
            _ => Err(ExceptionSpec::ExitBadarg),
        };
    }
    match selected_tcp_projection(value.tuple_arity())? {
        Some(4) => {
            let mut octets = [0u8; 4];
            for (index, byte) in octets.iter_mut().enumerate() {
                *byte = u8::try_from(selected_tcp_field(value, index, |part| {
                    part.as_small().ok_or(ExceptionSpec::ExitBadarg)
                })?)
                .map_err(|_| ExceptionSpec::ExitBadarg)?;
            }
            Ok(SelectedTcpListenAddress::Ip(IpAddr::V4(Ipv4Addr::from(
                octets,
            ))))
        }
        Some(8) => {
            let mut segments = [0u16; 8];
            for (index, segment) in segments.iter_mut().enumerate() {
                *segment = u16::try_from(selected_tcp_field(value, index, |part| {
                    part.as_small().ok_or(ExceptionSpec::ExitBadarg)
                })?)
                .map_err(|_| ExceptionSpec::ExitBadarg)?;
            }
            Ok(SelectedTcpListenAddress::Ip(IpAddr::V6(Ipv6Addr::from(
                segments,
            ))))
        }
        Some(2) => {
            let tag = selected_tcp_field(value, 0, |part| {
                selected_tcp_atom(part)?.ok_or(ExceptionSpec::ExitBadarg)
            })?;
            if tag.as_str() != "local" {
                return Err(ExceptionSpec::ExitBadarg);
            }
            selected_tcp_field(value, 1, selected_tcp_bytes).map(SelectedTcpListenAddress::Unix)
        }
        _ => Err(ExceptionSpec::ExitBadarg),
    }
}

struct SelectedTcpListenOptions {
    port: u16,
    family: Option<crate::classic_birth::ClassicTcpFamily>,
    address: SelectedTcpListenAddress,
    soft: crate::resource::SoftOpts,
    active: ActiveMode,
    notify_passive: bool,
    reuseaddr: bool,
    reuseport: bool,
    ipv6_only: Option<bool>,
    recbuf: Option<usize>,
    sndbuf: Option<usize>,
    priority: Option<i32>,
    netns: Option<Vec<u8>>,
    backlog: i32,
    kernel: Vec<ConnectKernelOpt>,
}

impl SelectedTcpListenOptions {
    fn new(port: u16) -> Self {
        Self {
            port,
            family: None,
            address: SelectedTcpListenAddress::Any,
            soft: crate::resource::SoftOpts::default(),
            active: ActiveMode::True,
            notify_passive: false,
            reuseaddr: false,
            reuseport: false,
            ipv6_only: None,
            recbuf: None,
            sndbuf: None,
            priority: None,
            netns: None,
            backlog: 128,
            kernel: Vec::new(),
        }
    }

    fn bind_address(&self) -> Result<Option<SocketAddr>, ExceptionSpec> {
        if self.family == Some(crate::classic_birth::ClassicTcpFamily::Local) {
            return match self.address {
                SelectedTcpListenAddress::Any
                | SelectedTcpListenAddress::Loopback
                | SelectedTcpListenAddress::Unix(_)
                    if self.port == 0 =>
                {
                    Ok(None)
                }
                _ => Err(ExceptionSpec::ExitBadarg),
            };
        }
        if matches!(self.address, SelectedTcpListenAddress::Unix(_)) {
            return Ok(None);
        }
        let inet6 = self.family.map_or(
            matches!(self.address, SelectedTcpListenAddress::Ip(IpAddr::V6(_))),
            |family| family == crate::classic_birth::ClassicTcpFamily::Inet6,
        );
        let ip = match (&self.address, inet6) {
            (SelectedTcpListenAddress::Any, false) => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            (SelectedTcpListenAddress::Any, true) => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            (SelectedTcpListenAddress::Loopback, false) => IpAddr::V4(Ipv4Addr::LOCALHOST),
            (SelectedTcpListenAddress::Loopback, true) => IpAddr::V6(Ipv6Addr::LOCALHOST),
            (SelectedTcpListenAddress::Ip(IpAddr::V4(ip)), false) => IpAddr::V4(*ip),
            (SelectedTcpListenAddress::Ip(IpAddr::V6(ip)), true) => IpAddr::V6(*ip),
            _ => return Err(ExceptionSpec::ExitBadarg),
        };
        Ok(Some(SocketAddr::new(ip, self.port)))
    }

    fn linger_zero(&self) -> bool {
        self.kernel
            .iter()
            .rev()
            .find_map(|option| match option {
                ConnectKernelOpt::Linger(on, seconds) => Some(*on && *seconds == 0),
                _ => None,
            })
            .unwrap_or(false)
    }

    fn push_kernel(&mut self, option: ConnectKernelOpt) -> Result<(), ExceptionSpec> {
        self.kernel
            .try_reserve(1)
            .map_err(|_| ExceptionSpec::SystemLimit)?;
        self.kernel.push(option);
        Ok(())
    }
}

fn selected_tcp_listen_port(value: TermRef<'_>) -> Result<u16, ExceptionSpec> {
    if let Some(port) = value.as_small() {
        return u16::try_from(port).map_err(|_| ExceptionSpec::ExitBadarg);
    }
    if let Some(name) = selected_tcp_atom(value)? {
        return service_name_to_port(name.as_str()).ok_or(ExceptionSpec::ExitBadarg);
    }
    Err(ExceptionSpec::ExitBadarg)
}

fn selected_tcp_listen_option(
    option: TermRef<'_>,
    config: &mut SelectedTcpListenOptions,
) -> Result<(), ExceptionSpec> {
    if let Some(atom) = selected_tcp_atom(option)? {
        match atom.as_str() {
            "inet" if config.family.is_none() => {
                config.family = Some(crate::classic_birth::ClassicTcpFamily::Inet)
            }
            "inet6" if config.family.is_none() => {
                config.family = Some(crate::classic_birth::ClassicTcpFamily::Inet6)
            }
            "inet" | "inet6" => {}
            "binary" => config.soft.binary_mode = 1,
            "list" => config.soft.binary_mode = 0,
            _ => return Err(ExceptionSpec::ExitBadarg),
        }
        return Ok(());
    }
    if selected_tcp_projection(option.tuple_arity())? != Some(2) {
        return Err(ExceptionSpec::ExitBadarg);
    }
    let name = selected_tcp_field(option, 0, |field| {
        selected_tcp_atom(field)?.ok_or(ExceptionSpec::ExitBadarg)
    })?;
    selected_tcp_field(option, 1, |value| {
        match name.as_str() {
            "ip" | "ifaddr" => config.address = selected_tcp_ip(value)?,
            "port" => {
                config.port = u16::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                    .map_err(|_| ExceptionSpec::ExitBadarg)?;
            }
            "mode" => {
                let mode = selected_tcp_atom(value)?.ok_or(ExceptionSpec::ExitBadarg)?;
                config.soft.binary_mode = match mode.as_str() {
                    "binary" => 1,
                    "list" => 0,
                    _ => return Err(ExceptionSpec::ExitBadarg),
                };
            }
            "packet" => {
                config.soft.packet = if let Some(size) = value.as_small() {
                    match size {
                        0 | 1 | 2 | 4 => PacketMode::Size(size as u8),
                        _ => return Err(ExceptionSpec::ExitBadarg),
                    }
                } else {
                    let name = selected_tcp_atom(value)?.ok_or(ExceptionSpec::ExitBadarg)?;
                    PacketMode::Named(name.as_str().to_owned())
                };
            }
            "active" => {
                if let Some(mode) = selected_tcp_atom(value)? {
                    config.active = match mode.as_str() {
                        "true" => ActiveMode::True,
                        "false" => ActiveMode::Passive,
                        "once" => ActiveMode::Once,
                        _ => return Err(ExceptionSpec::ExitBadarg),
                    };
                    config.notify_passive = false;
                } else {
                    let count = value.as_small().ok_or(ExceptionSpec::ExitBadarg)?;
                    if !(-32768..=32767).contains(&count) {
                        return Err(ExceptionSpec::ExitBadarg);
                    }
                    config.active = if count > 0 {
                        ActiveMode::Multi(count as u32)
                    } else {
                        ActiveMode::Passive
                    };
                    config.notify_passive = count <= 0;
                }
            }
            "reuseaddr" => config.reuseaddr = selected_tcp_bool(value)?,
            "reuseport" => config.reuseport = selected_tcp_bool(value)?,
            "ipv6_v6only" => config.ipv6_only = Some(selected_tcp_bool(value)?),
            "recbuf" | "sndbuf" => {
                let bytes = usize::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                    .map_err(|_| ExceptionSpec::ExitBadarg)?;
                if bytes == 0 {
                    return Err(ExceptionSpec::ExitBadarg);
                }
                if name.as_str() == "recbuf" {
                    config.push_kernel(ConnectKernelOpt::RecvBuffer(bytes))?;
                    config.recbuf = Some(bytes);
                    if !config.soft.buffer_explicit && bytes > config.soft.buffer as usize {
                        config.soft.buffer = u32::try_from(bytes).unwrap_or(u32::MAX);
                    }
                } else {
                    config.push_kernel(ConnectKernelOpt::SendBuffer(bytes))?;
                    config.sndbuf = Some(bytes);
                }
            }
            "priority" => {
                let priority = i32::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                    .map_err(|_| ExceptionSpec::ExitBadarg)?;
                config.priority = Some(priority);
                config.soft.priority = priority;
                config.soft.priority_explicit = true;
            }
            "nodelay" => {
                config.push_kernel(ConnectKernelOpt::NoDelay(selected_tcp_bool(value)?))?
            }
            "keepalive" => {
                config.push_kernel(ConnectKernelOpt::KeepAlive(selected_tcp_bool(value)?))?
            }
            "recvtos" => {
                config.push_kernel(ConnectKernelOpt::RecvTos(selected_tcp_bool(value)?))?
            }
            "recvtclass" => {
                config.push_kernel(ConnectKernelOpt::RecvTclass(selected_tcp_bool(value)?))?
            }
            "recvttl" => {
                config.push_kernel(ConnectKernelOpt::RecvTtl(selected_tcp_bool(value)?))?
            }
            "tos" => config.push_kernel(ConnectKernelOpt::Tos(selected_tcp_u32(value)?))?,
            "tclass" => config.push_kernel(ConnectKernelOpt::Tclass(selected_tcp_u32(value)?))?,
            "ttl" => config.push_kernel(ConnectKernelOpt::Ttl(selected_tcp_u32(value)?))?,
            "keepcnt" => {
                config.push_kernel(ConnectKernelOpt::KeepCount(selected_tcp_u32(value)?))?
            }
            "keepidle" => {
                config.push_kernel(ConnectKernelOpt::KeepIdle(selected_tcp_u32(value)?))?
            }
            "keepintvl" => {
                config.push_kernel(ConnectKernelOpt::KeepInterval(selected_tcp_u32(value)?))?
            }
            "user_timeout" => {
                let ms = selected_tcp_u32(value)?;
                config.soft.user_timeout = ms;
                config.push_kernel(ConnectKernelOpt::UserTimeout(ms))?;
            }
            "linger" => {
                if selected_tcp_projection(value.tuple_arity())? != Some(2) {
                    return Err(ExceptionSpec::ExitBadarg);
                }
                let on = selected_tcp_field(value, 0, selected_tcp_bool)?;
                let seconds = selected_tcp_field(value, 1, selected_tcp_u32)?;
                config.push_kernel(ConnectKernelOpt::Linger(on, seconds))?;
            }
            "deliver" => {
                config.soft.deliver_term =
                    match selected_tcp_atom(value)?.as_ref().map(|atom| atom.as_str()) {
                        Some("term") => 1,
                        Some("port") => 0,
                        _ => return Err(ExceptionSpec::ExitBadarg),
                    };
            }
            "delay_send" => config.soft.delay_send = selected_tcp_bool(value)?,
            "exit_on_close" => config.soft.exit_on_close = i32::from(selected_tcp_bool(value)?),
            "show_econnreset" => config.soft.show_econnreset = selected_tcp_bool(value)?,
            "read_ahead" => config.soft.read_ahead = selected_tcp_bool(value)?,
            "debug" => config.soft.debug = selected_tcp_bool(value)?,
            "send_timeout_close" => {
                config.soft.send_timeout_close = i32::from(selected_tcp_bool(value)?)
            }
            "send_timeout" => {
                config.soft.send_timeout_ms = match value.as_small() {
                    Some(ms) => Some(u64::try_from(ms).map_err(|_| ExceptionSpec::ExitBadarg)?),
                    None if selected_tcp_atom(value)?
                        .as_ref()
                        .is_some_and(|atom| atom.as_str() == "infinity") =>
                    {
                        None
                    }
                    _ => return Err(ExceptionSpec::ExitBadarg),
                };
            }
            "packet_size" => config.soft.packet_size = selected_tcp_u32(value)?,
            "high_watermark" => {
                let n = selected_tcp_u32(value)?;
                config.soft.low_watermark = config.soft.low_watermark.min(n);
                config.soft.high_watermark = n;
            }
            "low_watermark" => {
                let n = selected_tcp_u32(value)?;
                config.soft.high_watermark = config.soft.high_watermark.max(n);
                config.soft.low_watermark = n;
            }
            "high_msgq_watermark" => {
                let n = selected_tcp_u32(value)? as usize;
                config.soft.low_msgq_watermark = config.soft.low_msgq_watermark.min(n);
                config.soft.high_msgq_watermark = n;
            }
            "low_msgq_watermark" => {
                let n = selected_tcp_u32(value)? as usize;
                config.soft.high_msgq_watermark = config.soft.high_msgq_watermark.max(n);
                config.soft.low_msgq_watermark = n;
            }
            "buffer" => {
                config.soft.buffer =
                    u32::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                        .map_err(|_| ExceptionSpec::ExitBadarg)?
                        .max(1);
                config.soft.buffer_explicit = true;
            }
            "header" => {
                config.soft.header =
                    u32::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                        .map_err(|_| ExceptionSpec::ExitBadarg)?;
            }
            "netns" => config.netns = Some(selected_tcp_bytes(value)?),
            "backlog" => {
                config.backlog = i32::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                    .map_err(|_| ExceptionSpec::ExitBadarg)?;
            }
            _ => return Err(ExceptionSpec::ExitBadarg),
        }
        Ok(())
    })
}

fn selected_tcp_listen_options(
    value: TermRef<'_>,
    port: u16,
) -> Result<SelectedTcpListenOptions, ExceptionSpec> {
    let mut config = SelectedTcpListenOptions::new(port);
    let mut failure = None;
    let end = selected_tcp_projection(value.visit_list(usize::MAX, |item| {
        match item {
            TermRefListItem::Element(option) => {
                if let Err(error) = selected_tcp_listen_option(option, &mut config) {
                    failure = Some(error);
                }
            }
            TermRefListItem::ImproperTail(_) => failure = Some(ExceptionSpec::ExitBadarg),
        }
        failure.is_none()
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    if matches!(end, RegionSetListVisit::Proper { .. }) {
        Ok(config)
    } else {
        Err(ExceptionSpec::ExitBadarg)
    }
}

struct PreparedSelectedTcpListen {
    identity: socket_delivery::SocketIdentity,
    resource: Option<Resource<ListenerState>>,
    socket: dreamvm_term::ResourceRef,
    owner: Option<dreamvm_term::Pid>,
    notify_passive: bool,
}

impl PreparedSelectedTcpListen {
    fn commit(self) {
        let resource = self
            .resource
            .as_ref()
            .expect("one selected TCP listen publication");
        current_or_standalone_tcp_registry()
            .insert_listener(self.socket.as_ptr() as usize, resource.clone());
        self.activate(&socket_delivery::current_or_fallback());
    }

    fn activate(mut self, deliveries: &socket_delivery::SocketDeliveryRegistry) {
        if self.notify_passive
            && let Some(owner) = self.owner.take()
        {
            deliveries.notify_passive(owner, self.identity.clone(), SocketKind::Tcp);
        }
    }
}

enum SelectedTcpListenResult {
    Ready(PreparedSelectedTcpListen),
    Error(erly_symbols::Atom),
    Raise(ExceptionSpec),
}

fn prepare_selected_tcp_listen(config: SelectedTcpListenOptions) -> SelectedTcpListenResult {
    prepare_classic_tcp_listen(
        config,
        async_bif::owning_pid_attribution(),
        dreamvm_resources::io_accounting::current_or_standalone(),
        None,
        None,
    )
}

enum SelectedTcpListenOpenFailure {
    Error(erly_symbols::Atom),
    Raise(ExceptionSpec),
}

// Keep the actual owned descriptor until the selected consumer constructs
// its native listener view or canonical mutable-role stream backing.
fn open_selected_tcp_listener(
    config: &SelectedTcpListenOptions,
) -> Result<(socket2::Socket, Endpoint), SelectedTcpListenOpenFailure> {
    if tokio::runtime::Handle::try_current().is_err() {
        return Err(SelectedTcpListenOpenFailure::Raise(
            ExceptionSpec::NoRuntime,
        ));
    }
    let endpoint = match config.bind_address() {
        Ok(endpoint) => endpoint,
        Err(reason) => return Err(SelectedTcpListenOpenFailure::Raise(reason)),
    };
    let opened: std::io::Result<(socket2::Socket, Endpoint)> = (|| {
        if matches!(
            config.family,
            Some(crate::classic_birth::ClassicTcpFamily::Local)
        ) || matches!(config.address, SelectedTcpListenAddress::Unix(_))
        {
            if config.port != 0 {
                return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
            }
            let path = match &config.address {
                SelectedTcpListenAddress::Unix(path) => path.as_slice(),
                SelectedTcpListenAddress::Any | SelectedTcpListenAddress::Loopback => &[],
                SelectedTcpListenAddress::Ip(_) => unreachable!("local family was validated"),
            };
            let socket = crate::resource::bound_unix_socket(path, socket2::Type::STREAM)?;
            if matches!(config.address, SelectedTcpListenAddress::Loopback)
                || matches!(&config.address, SelectedTcpListenAddress::Unix(path) if path.is_empty())
            {
                rustix::net::bind(&socket, &rustix::net::SocketAddrUnix::new_unnamed())?;
            }
            socket.listen(config.backlog)?;
            let bound = crate::resource::socket2_endpoint(socket.local_addr()?)
                .ok_or_else(|| std::io::Error::from_raw_os_error(libc::EINVAL))?;
            return Ok((socket, bound));
        }
        let address = endpoint.expect("inet selected listen has bind address");
        let domain = socket2::Domain::for_address(address);
        let socket = match config.netns.as_deref() {
            Some(path) => crate::resource::namespace_socket(
                path,
                domain,
                socket2::Type::STREAM,
                Some(socket2::Protocol::TCP),
            )?,
            None => {
                socket2::Socket::new(domain, socket2::Type::STREAM, Some(socket2::Protocol::TCP))?
            }
        };
        socket.set_reuse_address(config.reuseaddr)?;
        if config.reuseport {
            socket.set_reuse_port(true)?;
        }
        if let Some(value) = config.ipv6_only {
            socket.set_only_v6(value)?;
        }
        if let Some(value) = config.recbuf {
            socket.set_recv_buffer_size(value)?;
        }
        if let Some(value) = config.sndbuf {
            socket.set_send_buffer_size(value)?;
        }
        if let Some(value) = config.priority {
            socket_set_priority(&socket, value)?;
        }
        for option in &config.kernel {
            option.apply(&socket)?;
        }
        socket.bind(&address.into())?;
        socket.listen(config.backlog)?;
        socket.set_nonblocking(true)?;
        let bound = socket
            .local_addr()
            .ok()
            .and_then(crate::resource::socket2_endpoint)
            .unwrap_or(Endpoint::Inet(address));
        Ok((socket, bound))
    })();
    opened.map_err(|error| SelectedTcpListenOpenFailure::Error(classic_error_atom(&error)))
}

fn prepare_canonical_tcp_listener(
    config: SelectedTcpListenOptions,
    context: crate::ClassicBirthContext,
    registry: Arc<TcpRegistry>,
) -> Result<ClassicTcpBirthReady, crate::ClassicBirthFailure> {
    let (socket, _) = open_selected_tcp_listener(&config).map_err(|failure| match failure {
        SelectedTcpListenOpenFailure::Error(reason) => crate::ClassicBirthFailure::Error(reason),
        SelectedTcpListenOpenFailure::Raise(reason) => crate::ClassicBirthFailure::Raise(reason),
    })?;
    let descriptor = crate::socket_descriptor::ClassicSocket::owned(socket)
        .map_err(|error| crate::ClassicBirthFailure::Error(classic_error_atom(&error)))?;
    context.tcp_callback.set_linger_zero(config.linger_zero());
    let mut ready = prepare_linked_stream(
        AcceptedStream::External(descriptor),
        context,
        registry,
        config.soft,
        config.active,
        crate::resource::TcpRole::Listening,
    )?;
    if let ClassicTcpBirthResult::Connected(prepared) = &mut ready.0 {
        prepared.notify_passive = config.notify_passive;
    }
    Ok(ready)
}

fn prepare_classic_tcp_listen(
    config: SelectedTcpListenOptions,
    owner: Option<dreamvm_term::Pid>,
    accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    identity: Option<socket_delivery::SocketIdentity>,
    activity: Option<dreamvm_resources::port_profile::PortActivitySource>,
) -> SelectedTcpListenResult {
    let (socket, bound) = match open_selected_tcp_listener(&config) {
        Ok(opened) => opened,
        Err(SelectedTcpListenOpenFailure::Error(reason)) => {
            return SelectedTcpListenResult::Error(reason);
        }
        Err(SelectedTcpListenOpenFailure::Raise(reason)) => {
            return SelectedTcpListenResult::Raise(reason);
        }
    };
    let kind = match &bound {
        Endpoint::Unix(_) => {
            let listener: std::os::unix::net::UnixListener = socket.into();
            tokio::net::UnixListener::from_std(listener)
                .map(|listener| ListenerKind::Unix(Arc::new(listener)))
        }
        Endpoint::Inet(_) => {
            let listener: std::net::TcpListener = socket.into();
            TcpListener::from_std(listener).map(|listener| ListenerKind::Tcp(Arc::new(listener)))
        }
    };
    let kind = match kind {
        Ok(kind) => kind,
        Err(error) => return SelectedTcpListenResult::Error(classic_error_atom(&error)),
    };
    let state = ListenerState::new(kind, bound, owner.clone(), config.soft, accounting);
    let state = match activity {
        Some(source) => state.with_classic_activity(source),
        None => state,
    };
    state.set_listen_active(config.active);
    let resource = Resource::new_unregistered(state);
    let socket = resource.as_resource_ref();
    SelectedTcpListenResult::Ready(PreparedSelectedTcpListen {
        identity: identity.unwrap_or_else(|| socket.clone().into()),
        resource: Some(resource),
        socket,
        owner,
        notify_passive: config.notify_passive,
    })
}

/// Selected listen publishes the listener only after the owned `{ok, Socket}`
/// terminal installs. Failed construction closes the unpublished descriptor.

#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "listen", arity = 2, cost = 20)]
pub fn bif_listen_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let port = match args.with_term_ref(0, selected_tcp_listen_port) {
        Ok(Ok(port)) => port,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let options = match args.with_term_ref(1, |value| selected_tcp_listen_options(value, port)) {
        Ok(Ok(options)) => options,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    match prepare_selected_tcp_listen(options) {
        SelectedTcpListenResult::Error(reason) => selected_tcp_error(call, args, reason),
        SelectedTcpListenResult::Raise(reason) => selected_tcp_raise(call, reason),
        SelectedTcpListenResult::Ready(prepared) => {
            let socket = prepared.socket.clone();
            let outcome = match call.return_built(args, &[], move |builder| {
                let ok = builder.atom(atom_ok())?;
                let socket = builder.resource(socket)?;
                let result = builder.tuple(&[ok, socket])?;
                builder.select(result)
            }) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    return selected_tcp_raise(call, selected_tcp_install_exception(failure));
                }
            };
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                prepared.commit();
            }
            outcome
        }
    }
}

#[derive(Clone)]
struct SelectedTcpAcceptMeta {
    activity: Option<dreamvm_resources::port_profile::PortActivitySource>,
    identity: Option<socket_delivery::SocketIdentity>,
    deliveries: Arc<socket_delivery::SocketDeliveryRegistry>,
    registry: Option<Arc<TcpRegistry>>,
    owner: Option<dreamvm_term::Pid>,
    soft: crate::resource::SoftOpts,
    active: ActiveMode,
    notify_passive: bool,
    accounting: Arc<dreamvm_resources::io_accounting::IoAccounting>,
    handle: tokio::runtime::Handle,
}

struct PreparedSelectedTcpAccept {
    identity: socket_delivery::SocketIdentity,
    deliveries: Arc<socket_delivery::SocketDeliveryRegistry>,
    registry: Option<Arc<TcpRegistry>>,
    resource: Option<Resource<SocketState>>,
    socket: dreamvm_term::ResourceRef,
    delivery: Option<u64>,
    owner: Option<dreamvm_term::Pid>,
    active: ActiveMode,
    notify_passive: bool,
    handle: tokio::runtime::Handle,
}

impl PreparedSelectedTcpAccept {
    fn commit(self) {
        let resource = self
            .resource
            .as_ref()
            .expect("one selected TCP accept publication");
        self.registry
            .as_ref()
            .expect("selected resource provider retains its publication registry")
            .insert_socket(self.socket.as_ptr() as usize, resource.clone());
        self.activate();
    }

    fn activate(mut self) {
        let resource = self
            .resource
            .take()
            .expect("one selected TCP accept publication");
        if let (Some(delivery), Some(owner)) = (self.delivery.take(), self.owner.as_ref().cloned())
        {
            let inner = resource
                .with_value(|state| state.clone_inner())
                .expect("fresh selected TCP resource is open");
            let (tx, rx) = std::sync::mpsc::channel();
            assert!(
                self.deliveries.arm(delivery, self.active, owner, Some(rx)),
                "private selected TCP delivery survives publication"
            );
            inner.arm_budget(self.active);
            if matches!(&self.identity, socket_delivery::SocketIdentity::Port(_)) {
                resource
                    .with_value(|state| {
                        state.set_classic_delivery(
                            delivery,
                            crate::resource::ClassicActiveDelivery {
                                sender: tx,
                                waker: self.deliveries.waker_for_registration(delivery),
                            },
                        )
                    })
                    .expect("fresh canonical TCP resource is open");
                // End the role loan before selection and waker effects.
                let connected = self.active.is_active()
                    && *inner.role.lock().expect("TCP role mutex poisoned")
                        == crate::resource::TcpRole::Connected;
                if connected && let Some(wake) = inner.socket_fd.set_read_interest(true, true) {
                    wake.wake();
                }
            } else {
                spawn_socket_reader(
                    inner,
                    tx,
                    self.deliveries.waker_for_registration(delivery),
                    &self.handle,
                );
                resource
                    .with_value(|state| state.set_delivery_id(delivery))
                    .expect("fresh selected TCP resource is open");
            }
        }
        if self.notify_passive
            && let Some(owner) = self.owner.take()
        {
            self.deliveries
                .notify_passive(owner, self.identity.clone(), SocketKind::Tcp);
        }
    }
}

impl Drop for PreparedSelectedTcpAccept {
    fn drop(&mut self) {
        if let Some(delivery) = self.delivery.take() {
            self.deliveries.deregister(delivery);
        }
    }
}

enum SelectedTcpAcceptCompletion {
    Ready(PreparedSelectedTcpAccept),
    Error(erly_symbols::Atom),
}

fn selected_tcp_accept_completion(
    meta: SelectedTcpAcceptMeta,
    io: Result<AcceptedStream, std::io::Error>,
) -> SelectedTcpAcceptCompletion {
    let stream = match io {
        Ok(stream) => stream,
        Err(error) => return SelectedTcpAcceptCompletion::Error(classic_error_atom(&error)),
    };
    if meta.soft.priority_explicit && stream.apply_priority(meta.soft.priority).is_err() {
        return SelectedTcpAcceptCompletion::Error(atom_einval());
    }
    let state = match SocketState::new(stream, meta.owner.clone(), meta.accounting) {
        Ok(state) => state,
        Err(error) => return SelectedTcpAcceptCompletion::Error(classic_error_atom(&error)),
    };
    let state = match meta.activity {
        Some(source) => state.with_classic_activity(source),
        None => state,
    };
    state.set_soft_opts(meta.soft);
    let resource = Resource::new_unregistered(state);
    let socket = resource.as_resource_ref();
    let identity = meta.identity.unwrap_or_else(|| socket.clone().into());
    let delivery = if meta.active.is_active() {
        match meta.owner.clone() {
            Some(owner) => {
                match meta
                    .deliveries
                    .register(owner, identity.clone(), SocketKind::Tcp)
                {
                    Some(delivery) => Some(delivery),
                    None => return SelectedTcpAcceptCompletion::Error(atom_einval()),
                }
            }
            None => None,
        }
    } else {
        None
    };
    SelectedTcpAcceptCompletion::Ready(PreparedSelectedTcpAccept {
        identity,
        deliveries: meta.deliveries,
        registry: meta.registry,
        resource: Some(resource),
        socket,
        delivery,
        owner: meta.owner,
        active: meta.active,
        notify_passive: meta.notify_passive,
        handle: meta.handle,
    })
}

pub(crate) fn prepare_linked_stream(
    io: AcceptedStream,
    context: crate::ClassicBirthContext,
    registry: Arc<TcpRegistry>,
    soft: crate::resource::SoftOpts,
    active: ActiveMode,
    role: crate::resource::TcpRole,
) -> Result<ClassicTcpBirthReady, crate::ClassicBirthFailure> {
    let state = SocketState::new_with_role(io, context.owner.clone(), context.accounting, role)
        .map_err(|error| crate::ClassicBirthFailure::Error(classic_error_atom(&error)))?
        .with_tcp_callback(context.tcp_callback);
    let state = match context.activity {
        Some(source) => state.with_classic_activity(source),
        None => state,
    };
    state.set_soft_opts(soft);
    state.set_unregistered_active(active);
    let resource = Resource::new_unregistered(state);
    let socket = resource.as_resource_ref();
    let identity = context
        .identity
        .expect("linked descriptor retains original Port identity");
    // Canonical input always retains one delivery channel. A rejected option
    // prefix may change active intent while only an older event is selected.
    let delivery = match context.owner.clone() {
        Some(owner) => Some(
            context
                .deliveries
                .register(owner, identity.clone(), SocketKind::Tcp)
                .ok_or(crate::ClassicBirthFailure::Raise(ExceptionSpec::Badarg))?,
        ),
        None => None,
    };
    Ok(ClassicTcpBirthReady(ClassicTcpBirthResult::Connected(
        PreparedSelectedTcpAccept {
            identity,
            deliveries: context.deliveries,
            registry: Some(registry),
            resource: Some(resource),
            socket,
            delivery,
            owner: context.owner,
            active,
            notify_passive: false,
            handle: context.handle,
        },
    )))
}

struct SelectedTcpAcceptResume {
    meta: SelectedTcpAcceptMeta,
    io: Result<AcceptedStream, std::io::Error>,
}

impl ResumeRecipe for SelectedTcpAcceptResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match selected_tcp_accept_completion(self.meta, self.io) {
            SelectedTcpAcceptCompletion::Error(reason) => context.return_term(|builder, roots| {
                debug_assert!(roots.is_empty());
                crate::selected_build::error_result(builder, reason)
            }),
            SelectedTcpAcceptCompletion::Ready(prepared) => {
                let socket = prepared.socket.clone();
                let disposition = context.return_term(move |builder, roots| {
                    debug_assert!(roots.is_empty());
                    crate::selected_build::resource_result(builder, socket)
                })?;
                if disposition.returned() {
                    prepared.commit();
                }
                Ok(disposition)
            }
        }
    }
}

fn selected_tcp_accept_resume(
    meta: SelectedTcpAcceptMeta,
    io: Result<AcceptedStream, std::io::Error>,
) -> Box<dyn ResumeRecipe + Send> {
    Box::new(SelectedTcpAcceptResume { meta, io })
}

struct SelectedTcpErrorResume {
    reason: erly_symbols::Atom,
}

impl ResumeRecipe for SelectedTcpErrorResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_term(|builder, roots| {
            debug_assert!(roots.is_empty());
            crate::selected_build::error_result(builder, self.reason)
        })
    }
}

fn selected_tcp_cancelled_resume(reason: erly_symbols::Atom) -> Box<dyn ResumeRecipe + Send> {
    Box::new(SelectedTcpErrorResume { reason })
}

fn selected_tcp_accept_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    meta: SelectedTcpAcceptMeta,
    io: Result<AcceptedStream, std::io::Error>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match selected_tcp_accept_completion(meta, io) {
        SelectedTcpAcceptCompletion::Error(reason) => selected_tcp_error(call, args, reason),
        SelectedTcpAcceptCompletion::Ready(prepared) => {
            let socket = prepared.socket.clone();
            let outcome = match call.return_built(args, &[], move |builder| {
                let ok = builder.atom(atom_ok())?;
                let socket = builder.resource(socket)?;
                let result = builder.tuple(&[ok, socket])?;
                builder.select(result)
            }) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    return selected_tcp_raise(call, selected_tcp_install_exception(failure));
                }
            };
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                prepared.commit();
            }
            outcome
        }
    }
}

fn selected_tcp_accept_timeout(value: TermRef<'_>) -> Result<Option<u64>, ExceptionSpec> {
    if let Some(ms) = value.as_small() {
        return u64::try_from(ms)
            .map(Some)
            .map_err(|_| ExceptionSpec::Badarg);
    }
    if selected_tcp_atom(value)?
        .as_ref()
        .is_some_and(|atom| atom.as_str() == "infinity")
    {
        return Ok(None);
    }
    Err(ExceptionSpec::Badarg)
}

fn selected_tcp_accept<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    timeout: Option<u64>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, selected_tcp_socket_input) {
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::Live {
            resource,
            identity: _identity,
        }))) => resource,
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::UnresolvedPort(_)))) => {
            return dreamvm_bif_traits::NativeOutcome::NotHandled;
        }
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::ClosedPort(_port)))) => {
            return selected_tcp_error(call, args, atom_closed());
        }
        Ok(Ok(None)) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(listener) = lookup_listener(&resource) else {
        return if is_closed_handle(&resource) {
            selected_tcp_error(call, args, atom_closed())
        } else {
            selected_tcp_raise(call, ExceptionSpec::Badarg)
        };
    };
    let (cell, soft, active, accounting) = match listener.with_value(|listener| {
        (
            listener.clone_inner(),
            listener.soft_opts(),
            listener.listen_active(),
            listener.io_accounting(),
        )
    }) {
        Ok(parts) => parts,
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
    };
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle,
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::NoRuntime),
    };
    let meta = SelectedTcpAcceptMeta {
        activity: None,
        identity: None,
        deliveries: socket_delivery::current_or_fallback(),
        registry: Some(current_or_standalone_tcp_registry()),
        owner: async_bif::owning_pid_attribution(),
        soft,
        active,
        notify_passive: false,
        accounting,
        handle,
    };
    let cancel_reason = classic_error_atom(&std::io::Error::new(
        std::io::ErrorKind::UnexpectedEof,
        "accept cancelled",
    ));
    let task_meta = meta.clone();
    match trap_io_build(
        async move {
            match timeout {
                None => listener_accept(&cell).await,
                Some(ms) => match tokio::time::timeout(
                    std::time::Duration::from_millis(ms),
                    listener_accept(&cell),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout")),
                },
            }
        },
        || {
            Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "accept cancelled",
            ))
        },
        move |io| selected_tcp_accept_resume(task_meta, io),
        move || selected_tcp_cancelled_resume(cancel_reason),
    ) {
        Ok(InetTrapAdmission::Immediate(io)) => selected_tcp_accept_terminal(call, args, meta, io),
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_tcp_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_tcp_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "accept", arity = 1, cost = 50)]
pub fn bif_accept_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_tcp_accept(call, args, None)
}

#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "accept", arity = 2, cost = 50)]
pub fn bif_accept_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let timeout = match args.with_term_ref(1, selected_tcp_accept_timeout) {
        Ok(Ok(timeout)) => timeout,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    selected_tcp_accept(call, args, timeout)
}

// ---------------------------------------------------------------------------
// prim_inet:async_accept/2
// ---------------------------------------------------------------------------

// The `prim_inet` async-operation reference counter lives on `ListenerState`
// (`ListenerState::next_async_ref`), one independent counter per listen socket.
// OTP's C inet driver keeps it per descriptor (`desc->op_ref`, minted via
// `NEW_ASYNC_ID(desc) ((desc)->op_ref++ & 0xffff)` in
// `erts/emulator/drivers/common/inet_drv.c`), so two distinct listen sockets
// have independent ref sequences and `{inet_async, L1, N, _}` /
// `{inet_async, L2, N, _}` never collide by sharing a process-global counter.
//
// Note: the Erlang-ref `mint_async_ref` function and the
// `dreamvm_term::next_ref_counter` call it used have been removed.  DREAM no
// longer uses Erlang-reference terms for prim_inet async operations -- they must
// be plain integers.

// ---------------------------------------------------------------------------
// gen_tcp:connect/3
// ---------------------------------------------------------------------------

enum SelectedTcpConnectReply {
    Stream(AcceptedStream),
    Error(erly_symbols::Atom),
    ExitBadarg,
}

fn selected_tcp_connect_reply(io: Result<AcceptedStream, ConnectError>) -> SelectedTcpConnectReply {
    match io {
        Ok(stream) => SelectedTcpConnectReply::Stream(stream),
        Err(ConnectError::NxDomain) => {
            SelectedTcpConnectReply::Error(crate::atoms::atom_nxdomain())
        }
        Err(ConnectError::Timeout) => SelectedTcpConnectReply::Error(atom_timeout()),
        Err(ConnectError::Io(error)) => {
            let reason = classic_error_atom(&error);
            if reason == atom_einval() {
                SelectedTcpConnectReply::ExitBadarg
            } else {
                SelectedTcpConnectReply::Error(reason)
            }
        }
    }
}

struct SelectedTcpConnectResume {
    meta: SelectedTcpAcceptMeta,
    io: Result<AcceptedStream, ConnectError>,
}

impl ResumeRecipe for SelectedTcpConnectResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match selected_tcp_connect_reply(self.io) {
            SelectedTcpConnectReply::Error(reason) => context.return_term(|builder, roots| {
                debug_assert!(roots.is_empty());
                crate::selected_build::error_result(builder, reason)
            }),
            SelectedTcpConnectReply::ExitBadarg => {
                context.raise_term(dreamvm_error::Class::Exit, |builder, roots| {
                    debug_assert!(roots.is_empty());
                    let reason = builder.atom(atom_badarg())?;
                    builder.select_result(reason)
                })
            }
            SelectedTcpConnectReply::Stream(stream) => {
                match selected_tcp_accept_completion(self.meta, Ok(stream)) {
                    SelectedTcpAcceptCompletion::Error(reason) if reason == atom_einval() => {
                        context.raise_term(dreamvm_error::Class::Exit, |builder, roots| {
                            debug_assert!(roots.is_empty());
                            let reason = builder.atom(atom_badarg())?;
                            builder.select_result(reason)
                        })
                    }
                    SelectedTcpAcceptCompletion::Error(reason) => {
                        context.return_term(|builder, roots| {
                            debug_assert!(roots.is_empty());
                            crate::selected_build::error_result(builder, reason)
                        })
                    }
                    SelectedTcpAcceptCompletion::Ready(prepared) => {
                        let socket = prepared.socket.clone();
                        let disposition = context.return_term(move |builder, roots| {
                            debug_assert!(roots.is_empty());
                            crate::selected_build::resource_result(builder, socket)
                        })?;
                        if disposition.returned() {
                            prepared.commit();
                        }
                        Ok(disposition)
                    }
                }
            }
        }
    }
}

fn selected_tcp_connect_resume(
    meta: SelectedTcpAcceptMeta,
    io: Result<AcceptedStream, ConnectError>,
) -> Box<dyn ResumeRecipe + Send> {
    Box::new(SelectedTcpConnectResume { meta, io })
}

fn selected_tcp_connect_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    meta: SelectedTcpAcceptMeta,
    io: Result<AcceptedStream, ConnectError>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match selected_tcp_connect_reply(io) {
        SelectedTcpConnectReply::Error(reason) => selected_tcp_error(call, args, reason),
        SelectedTcpConnectReply::ExitBadarg => selected_tcp_raise(call, ExceptionSpec::ExitBadarg),
        SelectedTcpConnectReply::Stream(stream) => {
            let completion = selected_tcp_accept_completion(meta, Ok(stream));
            match completion {
                SelectedTcpAcceptCompletion::Error(reason) if reason == atom_einval() => {
                    selected_tcp_raise(call, ExceptionSpec::ExitBadarg)
                }
                SelectedTcpAcceptCompletion::Error(reason) => {
                    selected_tcp_error(call, args, reason)
                }
                SelectedTcpAcceptCompletion::Ready(prepared) => {
                    let socket = prepared.socket.clone();
                    let outcome = match call.return_built(args, &[], move |builder| {
                        let ok = builder.atom(atom_ok())?;
                        let socket = builder.resource(socket)?;
                        let result = builder.tuple(&[ok, socket])?;
                        builder.select(result)
                    }) {
                        Ok(outcome) => outcome,
                        Err(failure) => {
                            return selected_tcp_raise(
                                call,
                                selected_tcp_install_exception(failure),
                            );
                        }
                    };
                    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                        prepared.commit();
                    }
                    outcome
                }
            }
        }
    }
}

fn selected_tcp_connect<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    timeout: Option<u64>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let host = match args.with_term_ref(0, selected_tcp_connect_host) {
        Ok(Ok(host)) => host,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let port = match args.with_term_ref(1, selected_tcp_listen_port) {
        Ok(Ok(port)) => port,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let options = match args.with_term_ref(2, |value| selected_tcp_listen_options(value, 0)) {
        Ok(Ok(options)) => options,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    selected_tcp_connect_ready(
        call,
        args,
        SelectedTcpConnectTarget::Host(host, port),
        options,
        timeout,
    )
}

fn selected_tcp_connect_ready<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    target: SelectedTcpConnectTarget,
    options: SelectedTcpListenOptions,
    timeout: Option<u64>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let handle = match tokio::runtime::Handle::try_current() {
        Ok(handle) => handle,
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::NoRuntime),
    };
    let meta = SelectedTcpAcceptMeta {
        activity: None,
        identity: None,
        deliveries: socket_delivery::current_or_fallback(),
        registry: Some(current_or_standalone_tcp_registry()),
        owner: async_bif::owning_pid_attribution(),
        soft: options.soft.clone(),
        active: options.active,
        notify_passive: options.notify_passive,
        accounting: dreamvm_resources::io_accounting::current_or_standalone(),
        handle,
    };
    let cancel_reason = classic_error_atom(&std::io::Error::new(
        std::io::ErrorKind::UnexpectedEof,
        "connect cancelled",
    ));
    let task_meta = meta.clone();
    match trap_io_build(
        async move {
            let connect = selected_tcp_connect_attempt(target, &options);
            match timeout {
                None => connect.await,
                Some(ms) => {
                    match tokio::time::timeout(std::time::Duration::from_millis(ms), connect).await
                    {
                        Ok(result) => result,
                        Err(_) => Err(ConnectError::Timeout),
                    }
                }
            }
        },
        || {
            Err(ConnectError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "connect cancelled",
            )))
        },
        move |io| selected_tcp_connect_resume(task_meta, io),
        move || selected_tcp_cancelled_resume(cancel_reason),
    ) {
        Ok(InetTrapAdmission::Immediate(io)) => selected_tcp_connect_terminal(call, args, meta, io),
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_tcp_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_tcp_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "connect", arity = 3, cost = 30)]
pub fn bif_connect_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let shape = match args.with_term_ref(0, |host| selected_tcp_projection(host.class())) {
        Ok(Ok(shape)) => shape,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    if matches!(shape, dreamvm_term::LexicalTermClass::Map { .. }) {
        let address = match args.with_term_ref(0, selected_tcp_sockaddr_map) {
            Ok(Ok(Some(address))) => address,
            Ok(Ok(None)) => return dreamvm_bif_traits::NativeOutcome::NotHandled,
            Ok(Err(reason)) => return selected_tcp_raise(call, reason),
            Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
        };
        let options = match args.with_term_ref(1, |value| selected_tcp_listen_options(value, 0)) {
            Ok(Ok(options)) => options,
            Ok(Err(reason)) => return selected_tcp_raise(call, reason),
            Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
        };
        let timeout = match args.with_term_ref(2, selected_tcp_accept_timeout) {
            Ok(Ok(timeout)) => timeout,
            Ok(Err(reason)) => return selected_tcp_raise(call, reason),
            Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
        };
        return selected_tcp_connect_ready(
            call,
            args,
            SelectedTcpConnectTarget::SocketAddr(address),
            options,
            timeout,
        );
    }
    if !matches!(
        shape,
        dreamvm_term::LexicalTermClass::Tuple { .. }
            | dreamvm_term::LexicalTermClass::ListCell
            | dreamvm_term::LexicalTermClass::Nil
            | dreamvm_term::LexicalTermClass::Atom
    ) {
        return dreamvm_bif_traits::NativeOutcome::NotHandled;
    }
    selected_tcp_connect(call, args, None)
}

#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "connect", arity = 4, cost = 30)]
pub fn bif_connect_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let timeout = match args.with_term_ref(3, selected_tcp_accept_timeout) {
        Ok(Ok(timeout)) => timeout,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    selected_tcp_connect(call, args, timeout)
}

/// Connect a TCP stream, honouring a `{netns, Path}` open option.
///
/// Without `netns` this is `tokio::net::TcpStream::connect`. With it the
/// descriptor must be created inside the named namespace before the connect --
/// the namespace is fixed at `socket(2)` -- so the socket comes from
/// `namespace_socket` and the connect is driven on the reactor here.
async fn connect_tcp(
    netns: Option<&[u8]>,
    addr: SocketAddr,
    local_bind: Option<SocketAddr>,
    kernel_opts: &[ConnectKernelOpt],
) -> Result<tokio::net::TcpStream, std::io::Error> {
    let socket = match netns {
        Some(path) => crate::resource::namespace_socket(
            path,
            socket2::Domain::for_address(addr),
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )?,
        None => socket2::Socket::new(
            socket2::Domain::for_address(addr),
            socket2::Type::STREAM,
            Some(socket2::Protocol::TCP),
        )?,
    };
    apply_connect_kernel_opts(kernel_opts, &socket)?;
    if let Some(local_bind) = local_bind {
        socket.bind(&local_bind.into())?;
    }
    socket.set_nonblocking(true)?;
    let pending = match socket.connect(&addr.into()) {
        Ok(()) => false,
        Err(ref error) if error.raw_os_error() == Some(libc::EISCONN) => false,
        Err(error) if tcp_connect_in_progress(&error) => true,
        Err(error) => return Err(error),
    };
    let std_stream: std::net::TcpStream = socket.into();
    let stream = tokio::net::TcpStream::from_std(std_stream)?;
    if pending {
        stream.writable().await?;
        if let Some(error) = stream.take_error()? {
            return Err(error);
        }
    }
    Ok(stream)
}

/// Whether a `connect(2)` errno means "still running on the reactor".
fn tcp_connect_in_progress(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::WouldBlock
        || matches!(
            error.raw_os_error(),
            Some(libc::EINPROGRESS) | Some(libc::EALREADY)
        )
}

/// Connect a Unix-domain (`{local, Path}`) stream socket. `connect(2)` on an
/// `AF_UNIX` address is a single attempt with no name resolution; a failure (no
/// listener, missing path, permission) surfaces as its raw OS error, exactly as
/// OTP's `prim_socket:connect` reports the errno.
///
/// The address is built through [`crate::resource::classic_unix_sockaddr`] rather
/// than `tokio::net::UnixStream::connect`, whose `Path` argument cannot express
/// the leading NUL of a Linux abstract address. The connecting end stays
/// unbound, which is what OTP reports as `{local, <<>>}` from `sockname`.
async fn connect_unix(
    path: &[u8],
    local_path: Option<&[u8]>,
    autobind: bool,
    kernel_opts: &[ConnectKernelOpt],
) -> Result<AcceptedStream, ConnectError> {
    let socket =
        crate::resource::bound_unix_socket(local_path.unwrap_or(&[]), socket2::Type::STREAM)
            .map_err(ConnectError::Io)?;
    if autobind {
        rustix::net::bind(&socket, &rustix::net::SocketAddrUnix::new_unnamed())
            .map_err(|error| ConnectError::Io(error.into()))?;
    }
    apply_connect_kernel_opts(kernel_opts, &socket).map_err(ConnectError::Io)?;
    let address = crate::resource::classic_unix_sockaddr(path).map_err(ConnectError::Io)?;
    let pending = match rustix::net::connect(&socket, &address) {
        Ok(()) => false,
        // A full listen backlog is the one AF_UNIX case that does not complete
        // in the call; finish it on the reactor exactly as tokio's own
        // `UnixStream::connect` does.
        Err(e) if connect_in_progress(e) => true,
        Err(e) => return Err(ConnectError::Io(e.into())),
    };
    let std_stream: std::os::unix::net::UnixStream = socket.into();
    let stream = tokio::net::UnixStream::from_std(std_stream).map_err(ConnectError::Io)?;
    if pending {
        stream.writable().await.map_err(ConnectError::Io)?;
        if let Some(e) = stream.take_error().map_err(ConnectError::Io)? {
            return Err(ConnectError::Io(e));
        }
    }
    Ok(AcceptedStream::Unix(stream))
}

/// Whether a `connect(2)` errno means "still running on the reactor".
fn connect_in_progress(e: rustix::io::Errno) -> bool {
    matches!(
        e,
        rustix::io::Errno::INPROGRESS | rustix::io::Errno::AGAIN | rustix::io::Errno::ALREADY
    )
}

/// Outcome of a `connect/3,4` attempt.
enum ConnectError {
    /// OS-level I/O error.
    Io(std::io::Error),
    /// DNS resolution returned no addresses.
    NxDomain,
    /// `connect/4` timeout elapsed before the connection was established.
    Timeout,
}

/// A parsed `connect/3` host: either a concrete IP literal (no DNS needed) or a
/// hostname string that must be resolved by `tokio::net::lookup_host`.
pub(crate) enum ConnectHost {
    Ip(IpAddr),
    Name(String),
    /// A Unix-domain address `{local, Path}` -- the path bytes to `connect(2)`.
    Unix(Vec<u8>),
}

enum SelectedTcpConnectTarget {
    Host(ConnectHost, u16),
    SocketAddr(SocketAddr),
}

/// Project the public `connect/3` sockaddr overload without retaining any
/// resident map node across the host operation.
fn selected_tcp_sockaddr_map(value: TermRef<'_>) -> Result<Option<SocketAddr>, ExceptionSpec> {
    use dreamvm_term::{LexicalBoundedMapField as Field, RegionSetBoundedMapProjection};

    let pairs = match selected_tcp_projection(value.bounded_map_pairs(usize::MAX, 8))? {
        RegionSetBoundedMapProjection::Pairs(pairs) => pairs,
        RegionSetBoundedMapProjection::NotMap => return Ok(None),
        RegionSetBoundedMapProjection::Limit { .. } => return Err(ExceptionSpec::SystemLimit),
    };
    let field = |name: &str| {
        pairs.iter().find_map(|(key, value)| match key {
            Field::Atom(key) if key.as_str() == name => Some(value),
            _ => None,
        })
    };
    if pairs.iter().any(|(key, _)| match key {
        Field::Atom(key) => !matches!(
            key.as_str(),
            "family" | "addr" | "port" | "flowinfo" | "scope_id"
        ),
        _ => true,
    }) {
        return Ok(None);
    }
    let family = match field("family") {
        Some(Field::Atom(atom)) if atom.as_str() == "inet" => false,
        Some(Field::Atom(atom)) if atom.as_str() == "inet6" => true,
        _ => return Ok(None),
    };
    if !family && (field("flowinfo").is_some() || field("scope_id").is_some()) {
        return Ok(None);
    }
    let port = match field("port") {
        Some(Field::Small(port)) => match u16::try_from(*port) {
            Ok(port) => port,
            Err(_) => return Ok(None),
        },
        _ => return Ok(None),
    };
    let address = match (family, field("addr")) {
        (false, Some(Field::SmallTuple(parts))) if parts.len() == 4 => {
            let mut octets = [0u8; 4];
            for (octet, part) in octets.iter_mut().zip(parts.iter()) {
                *octet = match u8::try_from(*part) {
                    Ok(octet) => octet,
                    Err(_) => return Ok(None),
                };
            }
            IpAddr::V4(Ipv4Addr::from(octets))
        }
        (true, Some(Field::SmallTuple(parts))) if parts.len() == 8 => {
            let mut segments = [0u16; 8];
            for (segment, part) in segments.iter_mut().zip(parts.iter()) {
                *segment = match u16::try_from(*part) {
                    Ok(segment) => segment,
                    Err(_) => return Ok(None),
                };
            }
            IpAddr::V6(Ipv6Addr::from(segments))
        }
        (false, Some(Field::Atom(atom))) if atom.as_str() == "loopback" => {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        }
        (true, Some(Field::Atom(atom))) if atom.as_str() == "loopback" => {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        }
        _ => return Ok(None),
    };
    if let IpAddr::V6(address) = address {
        let scalar = |name: &str| match field(name) {
            Some(Field::Small(value)) => u32::try_from(*value).ok(),
            None => Some(0),
            _ => None,
        };
        let (Some(flowinfo), Some(scope_id)) = (scalar("flowinfo"), scalar("scope_id")) else {
            return Ok(None);
        };
        return Ok(Some(SocketAddr::V6(std::net::SocketAddrV6::new(
            address, port, flowinfo, scope_id,
        ))));
    }
    Ok(Some(SocketAddr::new(address, port)))
}

/// Detach a selected connect host before any DNS or descriptor work begins.
fn selected_tcp_connect_host(value: TermRef<'_>) -> Result<ConnectHost, ExceptionSpec> {
    if selected_tcp_projection(value.bitstring_bit_len())?.is_some() {
        return Err(ExceptionSpec::ExitBadarg);
    }
    if let Some(arity) = selected_tcp_projection(value.tuple_arity())? {
        return match arity {
            2 | 4 | 8 => match selected_tcp_ip(value)? {
                SelectedTcpListenAddress::Ip(ip) => Ok(ConnectHost::Ip(ip)),
                SelectedTcpListenAddress::Unix(path) => Ok(ConnectHost::Unix(path)),
                SelectedTcpListenAddress::Any | SelectedTcpListenAddress::Loopback => {
                    Err(ExceptionSpec::Badarg)
                }
            },
            _ => Err(ExceptionSpec::Badarg),
        };
    }
    let text = if let Some(atom) = selected_tcp_atom(value)? {
        match atom.as_str() {
            "any" => return Ok(ConnectHost::Ip(IpAddr::V4(Ipv4Addr::UNSPECIFIED))),
            "loopback" => return Ok(ConnectHost::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST))),
            name => {
                let mut text = String::new();
                text.try_reserve(name.len())
                    .map_err(|_| ExceptionSpec::SystemLimit)?;
                text.push_str(name);
                text
            }
        }
    } else {
        String::from_utf8(selected_tcp_bytes(value)?).map_err(|_| ExceptionSpec::Badarg)?
    };
    Ok(match text.parse::<IpAddr>() {
        Ok(ip) => ConnectHost::Ip(ip),
        Err(_) => ConnectHost::Name(text),
    })
}

fn selected_tcp_local_bind(
    config: &SelectedTcpListenOptions,
    remote: SocketAddr,
) -> std::io::Result<Option<SocketAddr>> {
    let remote_v6 = remote.is_ipv6();
    if config.family.is_some_and(|family| match family {
        crate::classic_birth::ClassicTcpFamily::Inet => remote_v6,
        crate::classic_birth::ClassicTcpFamily::Inet6 => !remote_v6,
        crate::classic_birth::ClassicTcpFamily::Local => true,
    }) {
        return Err(std::io::Error::from_raw_os_error(libc::EAFNOSUPPORT));
    }
    let ip = match &config.address {
        SelectedTcpListenAddress::Any if config.port == 0 => return Ok(None),
        SelectedTcpListenAddress::Any if remote_v6 => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        SelectedTcpListenAddress::Any => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        SelectedTcpListenAddress::Loopback if remote_v6 => IpAddr::V6(Ipv6Addr::LOCALHOST),
        SelectedTcpListenAddress::Loopback => IpAddr::V4(Ipv4Addr::LOCALHOST),
        SelectedTcpListenAddress::Ip(ip) if ip.is_ipv6() == remote_v6 => *ip,
        SelectedTcpListenAddress::Ip(_) | SelectedTcpListenAddress::Unix(_) => {
            return Err(std::io::Error::from_raw_os_error(libc::EAFNOSUPPORT));
        }
    };
    Ok(Some(SocketAddr::new(ip, config.port)))
}

async fn selected_tcp_connect_attempt(
    target: SelectedTcpConnectTarget,
    config: &SelectedTcpListenOptions,
) -> Result<AcceptedStream, ConnectError> {
    match target {
        SelectedTcpConnectTarget::SocketAddr(address) => {
            let local = selected_tcp_local_bind(config, address).map_err(ConnectError::Io)?;
            connect_tcp(config.netns.as_deref(), address, local, &config.kernel)
                .await
                .map(AcceptedStream::Tcp)
                .map_err(ConnectError::Io)
        }
        SelectedTcpConnectTarget::Host(ConnectHost::Ip(ip), port) => {
            let address = SocketAddr::new(ip, port);
            let local = selected_tcp_local_bind(config, address).map_err(ConnectError::Io)?;
            connect_tcp(config.netns.as_deref(), address, local, &config.kernel)
                .await
                .map(AcceptedStream::Tcp)
                .map_err(ConnectError::Io)
        }
        SelectedTcpConnectTarget::Host(ConnectHost::Unix(path), _) => {
            let local_family = config.family == Some(crate::classic_birth::ClassicTcpFamily::Local);
            let local = match &config.address {
                SelectedTcpListenAddress::Any => None,
                SelectedTcpListenAddress::Loopback if local_family => None,
                SelectedTcpListenAddress::Unix(path) => Some(path.as_slice()),
                _ => {
                    return Err(ConnectError::Io(std::io::Error::from_raw_os_error(
                        libc::EAFNOSUPPORT,
                    )));
                }
            };
            connect_unix(
                &path,
                local,
                matches!(config.address, SelectedTcpListenAddress::Loopback)
                    || matches!(&config.address, SelectedTcpListenAddress::Unix(path) if path.is_empty()),
                &config.kernel,
            )
            .await
        }
        SelectedTcpConnectTarget::Host(ConnectHost::Name(name), port) => {
            let addresses = tokio::net::lookup_host((name.as_str(), port))
                .await
                .map_err(|_| ConnectError::NxDomain)?;
            let mut last_error = None;
            let mut attempted = false;
            for address in addresses {
                if config.family.is_some_and(|family| match family {
                    crate::classic_birth::ClassicTcpFamily::Inet => address.is_ipv6(),
                    crate::classic_birth::ClassicTcpFamily::Inet6 => !address.is_ipv6(),
                    crate::classic_birth::ClassicTcpFamily::Local => true,
                }) {
                    continue;
                }
                attempted = true;
                let local = match selected_tcp_local_bind(config, address) {
                    Ok(local) => local,
                    Err(error) => {
                        last_error = Some(error);
                        continue;
                    }
                };
                match connect_tcp(config.netns.as_deref(), address, local, &config.kernel).await {
                    Ok(stream) => return Ok(AcceptedStream::Tcp(stream)),
                    Err(error) => last_error = Some(error),
                }
            }
            if !attempted {
                return Err(ConnectError::NxDomain);
            }
            Err(ConnectError::Io(
                last_error.expect("attempted connect has a result"),
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// gen_tcp:send/2
// ---------------------------------------------------------------------------

/// Copy iodata under its lexical root before the host send leaves the slot.
/// A list tail may be a binary, while byte integers are valid only as heads.
/// Reserves `header_prefix_len` zeroed leading bytes for length-prefixed framing.
fn selected_tcp_iodata(
    value: TermRef<'_>,
    header_prefix_len: usize,
) -> Result<Vec<u8>, ExceptionSpec> {
    if let dreamvm_term::LexicalTermClass::Binary { bit_len } =
        selected_tcp_projection(value.class())?
    {
        if !bit_len.is_multiple_of(8) {
            return Err(ExceptionSpec::Badarg);
        }
        let copied = selected_tcp_projection(value.with_binary_bytes(|source| {
            let total_len = header_prefix_len
                .checked_add(source.len())
                .ok_or(ExceptionSpec::SystemLimit)?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(total_len)
                .map_err(|_| ExceptionSpec::SystemLimit)?;
            bytes.resize(header_prefix_len, 0);
            bytes.extend_from_slice(source);
            Ok::<Vec<u8>, ExceptionSpec>(bytes)
        }))?;
        return copied.ok_or(ExceptionSpec::Badarg)?;
    }
    let mut bytes = Vec::new();
    if header_prefix_len > 0 {
        bytes
            .try_reserve(header_prefix_len)
            .map_err(|_| ExceptionSpec::SystemLimit)?;
        bytes.resize(header_prefix_len, 0);
    }
    let mut failure = None;
    let walk = selected_tcp_projection(value.walk_selected(|event| match event {
        TermRefWalkEvent::Leave { .. } => RegionSetTermWalkControl::Skip,
        TermRefWalkEvent::Enter { edge, value } => {
            let step = match value.class() {
                Ok(dreamvm_term::LexicalTermClass::Nil) => Ok(RegionSetTermWalkControl::Skip),
                Ok(dreamvm_term::LexicalTermClass::ListCell) => {
                    Ok(RegionSetTermWalkControl::ListCell)
                }
                Ok(dreamvm_term::LexicalTermClass::Integer)
                    if matches!(edge, RegionSetTermWalkEdge::ListHead) =>
                {
                    match value
                        .as_small()
                        .and_then(|number| u8::try_from(number).ok())
                    {
                        Some(byte) => bytes
                            .try_reserve(1)
                            .map_err(|_| ExceptionSpec::SystemLimit)
                            .map(|()| {
                                bytes.push(byte);
                                RegionSetTermWalkControl::Skip
                            }),
                        None => Err(ExceptionSpec::Badarg),
                    }
                }
                Ok(dreamvm_term::LexicalTermClass::Binary { .. }) => {
                    let copied = selected_tcp_projection(value.with_binary_bytes(|source| {
                        bytes
                            .try_reserve(source.len())
                            .map_err(|_| ExceptionSpec::SystemLimit)?;
                        bytes.extend_from_slice(source);
                        Ok::<(), ExceptionSpec>(())
                    }));
                    copied.and_then(|copied| {
                        copied
                            .ok_or(ExceptionSpec::Badarg)?
                            .map(|()| RegionSetTermWalkControl::Skip)
                    })
                }
                Ok(_) => Err(ExceptionSpec::Badarg),
                Err(rejection) => Err(match rejection {
                    dreamvm_term::RegionSetTermProjectionRejection::Allocation => {
                        ExceptionSpec::SystemLimit
                    }
                    _ => ExceptionSpec::RustPanic,
                }),
            };
            match step {
                Ok(control) => control,
                Err(error) => {
                    failure = Some(error);
                    RegionSetTermWalkControl::Stop
                }
            }
        }
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    match walk {
        RegionSetTermWalkVisit::Complete { .. } => Ok(bytes),
        RegionSetTermWalkVisit::Cycle { .. } | RegionSetTermWalkVisit::Stopped { .. } => {
            Err(ExceptionSpec::Badarg)
        }
    }
}

fn selected_tcp_data_path_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    resource: &dreamvm_term::ResourceRef,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if lookup_listener(resource).is_some() {
        selected_tcp_error(call, args, atom_enotconn())
    } else if is_closed_handle(resource) {
        selected_tcp_error(call, args, atom_closed())
    } else {
        selected_tcp_raise(call, ExceptionSpec::Badarg)
    }
}

struct SelectedTcpSendResume(TcpTrapReply);

impl ResumeRecipe for SelectedTcpSendResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        context.return_term(move |builder, roots| {
            debug_assert!(roots.is_empty());
            build_tcp_trap_reply(self.0, builder)
        })
    }
}

fn selected_tcp_send_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reply: TcpTrapReply,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    match reply {
        TcpTrapReply::Atom(atom) => call.return_atom(args, atom).unwrap_or_else(|failure| {
            selected_tcp_raise(call, selected_tcp_install_exception(failure))
        }),
        TcpTrapReply::Error(reason) => selected_tcp_error(call, args, reason),
    }
}

fn trap_selected_tcp_send<'call, F>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    inner: SocketInner,
    send_timeout_ms: Option<u64>,
    send_timeout_close: bool,
    sending: F,
) -> dreamvm_bif_traits::NativeOutcome<'call>
where
    F: std::future::Future<Output = Result<(), std::io::Error>> + Send + 'static,
{
    match trap_io_build(
        async move {
            let result = match send_timeout_ms {
                Some(ms) => {
                    match tokio::time::timeout(std::time::Duration::from_millis(ms), sending).await
                    {
                        Ok(result) => result,
                        Err(_) => {
                            if send_timeout_close {
                                socket_close_discarding(&inner);
                            }
                            return TcpTrapReply::Error(atom_timeout());
                        }
                    }
                }
                None => sending.await,
            };
            match result {
                Ok(()) => TcpTrapReply::Atom(atom_ok()),
                Err(error) => TcpTrapReply::Error(classic_error_atom(&error)),
            }
        },
        || TcpTrapReply::Error(atom_closed()),
        |reply| Box::new(SelectedTcpSendResume(reply)),
        || Box::new(SelectedTcpSendResume(TcpTrapReply::Error(atom_closed()))),
    ) {
        Ok(InetTrapAdmission::Immediate(reply)) => selected_tcp_send_terminal(call, args, reply),
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_tcp_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_tcp_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "send", arity = 2, cost = 15)]
pub fn bif_send_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, selected_tcp_socket_input) {
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::Live {
            resource,
            identity: _identity,
        }))) => resource,
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::UnresolvedPort(_)))) => {
            return dreamvm_bif_traits::NativeOutcome::NotHandled;
        }
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::ClosedPort(_port)))) => {
            return selected_tcp_error(call, args, atom_closed());
        }
        Ok(Ok(None)) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let socket_opt = lookup_socket(&resource);
    let header_prefix_len = socket_opt
        .as_ref()
        .and_then(|socket| {
            socket
                .with_value(
                    |state| match FrameMode::from_packet_mode(&state.soft_opts().packet) {
                        Some(FrameMode::LenPrefix(n)) => usize::from(n),
                        _ => 0,
                    },
                )
                .ok()
        })
        .unwrap_or(0);
    let mut data =
        match args.with_term_ref(1, |value| selected_tcp_iodata(value, header_prefix_len)) {
            Ok(Ok(data)) => data,
            Ok(Err(reason)) => return selected_tcp_raise(call, reason),
            Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
        };
    let Some(socket) = socket_opt else {
        if let Some(listener) = lookup_listener(&resource) {
            let Some(command_bytes) = data.len().checked_add(28) else {
                return selected_tcp_raise(call, ExceptionSpec::SystemLimit);
            };
            let sending = match listener.with_value(|state| {
                crate::resource::listener_send_port_command(state, command_bytes)
            }) {
                Ok(sending) => sending,
                Err(_) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
            };
            return match trap_io_build(
                async move {
                    match sending.await {
                        Ok(()) => TcpTrapReply::Atom(atom_ok()),
                        Err(error) => TcpTrapReply::Error(classic_error_atom(&error)),
                    }
                },
                || TcpTrapReply::Error(atom_closed()),
                |reply| Box::new(SelectedTcpSendResume(reply)),
                || Box::new(SelectedTcpSendResume(TcpTrapReply::Error(atom_closed()))),
            ) {
                Ok(InetTrapAdmission::Immediate(reply)) => {
                    selected_tcp_send_terminal(call, args, reply)
                }
                Ok(InetTrapAdmission::Trap(future)) => {
                    dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
                }
                Err(InetTrapAdmissionError::NoRuntime) => {
                    selected_tcp_raise(call, ExceptionSpec::NoRuntime)
                }
                Err(InetTrapAdmissionError::Storage) => {
                    selected_tcp_raise(call, ExceptionSpec::SystemLimit)
                }
            };
        }
        return selected_tcp_data_path_terminal(call, args, &resource);
    };
    let (inner, send_timeout_ms, send_timeout_close, packet) = match socket.with_value(|state| {
        (
            state.clone_inner(),
            state.send_timeout_ms(),
            state.send_timeout_close(),
            state.soft_opts().packet,
        )
    }) {
        Ok(parts) => parts,
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
    };
    // prim_inet:send prepends a 2-byte length and the pinned OTP ordinary
    // local reference encoding (26 bytes). Packet framing belongs to the
    // driver and is not part of port_command's accepted byte vector.
    let Some(body_len) = data.len().checked_sub(header_prefix_len) else {
        return selected_tcp_raise(call, ExceptionSpec::SystemLimit);
    };
    let Some(command_bytes) = body_len.checked_add(28) else {
        return selected_tcp_raise(call, ExceptionSpec::SystemLimit);
    };
    let actual_header = match FrameMode::from_packet_mode(&packet) {
        Some(FrameMode::LenPrefix(n)) => usize::from(n),
        _ => 0,
    };
    let data = if actual_header == header_prefix_len {
        if actual_header != 0 {
            let len_be = (body_len as u32).to_be_bytes();
            data[..actual_header].copy_from_slice(&len_be[len_be.len() - actual_header..]);
        }
        data
    } else {
        let body = &data[header_prefix_len..];
        let Some(total_len) = actual_header.checked_add(body.len()) else {
            return selected_tcp_raise(call, ExceptionSpec::SystemLimit);
        };
        let mut framed = Vec::new();
        if framed.try_reserve_exact(total_len).is_err() {
            return selected_tcp_raise(call, ExceptionSpec::SystemLimit);
        }
        if actual_header != 0 {
            let len_be = (body.len() as u32).to_be_bytes();
            framed.extend_from_slice(&len_be[len_be.len() - actual_header..]);
        }
        framed.extend_from_slice(body);
        framed
    };
    if async_bif::owning_pid_attribution().is_some()
        && tokio::runtime::Handle::try_current().is_ok()
    {
        let data =
            match crate::resource::try_socket_send_port_command_now(&inner, data, command_bytes) {
                crate::resource::SyncSocketSend::Completed(result) => {
                    let reply = match result {
                        Ok(()) => TcpTrapReply::Atom(atom_ok()),
                        Err(error) => TcpTrapReply::Error(classic_error_atom(&error)),
                    };
                    return selected_tcp_send_terminal(call, args, reply);
                }
                crate::resource::SyncSocketSend::Pending(sending) => {
                    return trap_selected_tcp_send(
                        call,
                        args,
                        inner,
                        send_timeout_ms,
                        send_timeout_close,
                        sending,
                    );
                }
                crate::resource::SyncSocketSend::Contended(data) => data,
            };
        let sending = crate::resource::socket_send_port_command(&inner, data, command_bytes);
        return trap_selected_tcp_send(
            call,
            args,
            inner,
            send_timeout_ms,
            send_timeout_close,
            sending,
        );
    }
    let sending = crate::resource::socket_send_port_command(&inner, data, command_bytes);
    trap_selected_tcp_send(
        call,
        args,
        inner,
        send_timeout_ms,
        send_timeout_close,
        sending,
    )
}

// The `{packet, http | http_bin}` term builder lives in
// `dreamvm-resources::http_delivery` (`http_parsed_to_term`) so the active-mode
// reader can defer the build off its task -- shipping the parsed structure in a
// `SocketMessage::FramedHttp` and building the tuple at delivery with the
// owner's `Region` installed. The passive `recv` path here builds the
// identical payload in-slot at trap resume. Re-exported so the in-crate callers
// keep resolving `http_parsed_to_term`.

// ---------------------------------------------------------------------------
// gen_tcp:recv/2,3
// ---------------------------------------------------------------------------

/// The raw I/O outcome a recv trap carries across the tokio-worker hop, kept as
/// DATA (bytes / parsed struct) rather than a built `Term`. The payload `Term`
/// is built from it later, in-slot at trap resume (`recv_io_to_term` runs in the
/// `trap_io_build` outer future with the resuming process's arena installed), so
/// a list-mode charlist's cons spine is GC-reclaimable instead of the off-slot
/// storage a worker-side build would require.
enum RecvIo {
    /// Raw / length-prefix / line framing: the de-framed bytes.
    Data(Result<Vec<u8>, std::io::Error>),
    /// `{packet, http*}`: the parsed request/response line + the binary flag.
    Http {
        binary: bool,
        parsed: Result<HttpParsed, std::io::Error>,
    },
}

fn build_recv_io(
    io: RecvIo,
    binary_mode: bool,
    header: u32,
    builder: &mut dreamvm_term::TermBuilder<'_>,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    let result = match io {
        RecvIo::Http {
            binary,
            parsed: Ok(parsed),
        } => {
            let parsed = crate::selected_build::http(builder, parsed, binary)?;
            crate::selected_build::ok_value(builder, parsed)?
        }
        RecvIo::Http {
            parsed: Err(error), ..
        }
        | RecvIo::Data(Err(error)) => {
            let reason = if error.kind() == std::io::ErrorKind::TimedOut {
                atom_timeout()
            } else {
                classic_error_atom(&error)
            };
            crate::selected_build::error(builder, reason)?
        }
        RecvIo::Data(Ok(data)) => {
            let payload = if binary_mode {
                crate::selected_build::binary_with_header(builder, data, header)?
            } else {
                crate::selected_build::charlist(builder, &data)?
            };
            crate::selected_build::ok_value(builder, payload)?
        }
    };
    builder.select_result(result)
}

struct SelectedTcpRecvResume {
    io: RecvIo,
    binary_mode: bool,
    header: u32,
}

impl ResumeRecipe for SelectedTcpRecvResume {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        let Self {
            io,
            binary_mode,
            header,
        } = *self;
        match io {
            RecvIo::Data(Ok(data)) => context.return_ok_bytes(data, binary_mode, header),
            other => context.return_term(move |builder, roots| {
                debug_assert!(roots.is_empty());
                build_recv_io(other, binary_mode, header, builder)
            }),
        }
    }
}

fn selected_tcp_native_bytes<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    bytes: Vec<u8>,
    binary: bool,
) -> Result<NativeBuilt<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    if binary {
        return builder.binary(bytes);
    }
    crate::selected_build::charlist(builder, &bytes)
}

fn selected_tcp_native_version<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    version: HttpVersion,
) -> Result<NativeBuilt<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let major = builder.small(i64::from(version.major))?;
    let minor = builder.small(i64::from(version.minor))?;
    builder.tuple(&[major, minor])
}

fn selected_tcp_native_uri<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    uri: HttpUri,
    binary: bool,
) -> Result<NativeBuilt<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    match uri {
        HttpUri::Star => builder.atom(erly_symbols::Atom::known("*")),
        HttpUri::AbsPath(path) => {
            let tag = builder.atom(erly_symbols::Atom::known("abs_path"))?;
            let path = selected_tcp_native_bytes(builder, path, binary)?;
            builder.tuple(&[tag, path])
        }
        HttpUri::AbsoluteUri {
            https,
            host,
            port,
            path,
        } => {
            let tag = builder.atom(erly_symbols::Atom::known("absoluteURI"))?;
            let scheme = builder.atom(erly_symbols::Atom::known(if https {
                "https"
            } else {
                "http"
            }))?;
            let host = selected_tcp_native_bytes(builder, host, binary)?;
            let port = match port {
                Some(port) => builder.small(i64::from(port))?,
                None => builder.atom(erly_symbols::Atom::known("undefined"))?,
            };
            let path = selected_tcp_native_bytes(builder, path, binary)?;
            builder.tuple(&[tag, scheme, host, port, path])
        }
        HttpUri::Scheme { scheme, rest } => {
            let tag = builder.atom(erly_symbols::Atom::known("scheme"))?;
            let scheme = selected_tcp_native_bytes(builder, scheme, binary)?;
            let rest = selected_tcp_native_bytes(builder, rest, binary)?;
            builder.tuple(&[tag, scheme, rest])
        }
        HttpUri::String(value) => selected_tcp_native_bytes(builder, value, binary),
    }
}

fn selected_tcp_native_http<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    parsed: HttpParsed,
    binary: bool,
) -> Result<NativeBuilt<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    match parsed {
        HttpParsed::Request {
            method,
            uri,
            version,
        } => {
            let tag = builder.atom(erly_symbols::Atom::known("http_request"))?;
            let method = match method {
                Ok(method) => builder.atom(erly_symbols::Atom::known(method))?,
                Err(method) => selected_tcp_native_bytes(builder, method, binary)?,
            };
            let uri = selected_tcp_native_uri(builder, uri, binary)?;
            let version = selected_tcp_native_version(builder, version)?;
            builder.tuple(&[tag, method, uri, version])
        }
        HttpParsed::Response {
            version,
            status,
            phrase,
        } => {
            let tag = builder.atom(erly_symbols::Atom::known("http_response"))?;
            let version = selected_tcp_native_version(builder, version)?;
            let status = builder.small(i64::from(status))?;
            let phrase = selected_tcp_native_bytes(builder, phrase, binary)?;
            builder.tuple(&[tag, version, status, phrase])
        }
        HttpParsed::Header {
            field,
            reserved,
            value,
        } => {
            let tag = builder.atom(erly_symbols::Atom::known("http_header"))?;
            let (number, field) = match field {
                Ok((number, name)) => (
                    builder.small(number as i64)?,
                    builder.atom(erly_symbols::Atom::known(name))?,
                ),
                Err(name) => (
                    builder.small(0)?,
                    selected_tcp_native_bytes(builder, name, binary)?,
                ),
            };
            let reserved = selected_tcp_native_bytes(builder, reserved, binary)?;
            let value = selected_tcp_native_bytes(builder, value, binary)?;
            builder.tuple(&[tag, number, field, reserved, value])
        }
        HttpParsed::Eoh => builder.atom(erly_symbols::Atom::known("http_eoh")),
        HttpParsed::Error(line) => {
            let tag = builder.atom(erly_symbols::Atom::known("http_error"))?;
            let line = selected_tcp_native_bytes(builder, line, binary)?;
            builder.tuple(&[tag, line])
        }
    }
}

fn selected_tcp_native_recv<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    io: RecvIo,
    binary_mode: bool,
    header: u32,
) -> Result<(), dreamvm_term::RegionSetTermBuildRejection> {
    let result = match io {
        RecvIo::Http {
            binary,
            parsed: Ok(parsed),
        } => {
            let payload = selected_tcp_native_http(builder, parsed, binary)?;
            let ok = builder.atom(atom_ok())?;
            builder.tuple(&[ok, payload])?
        }
        RecvIo::Http {
            parsed: Err(error), ..
        }
        | RecvIo::Data(Err(error)) => {
            let reason = if error.kind() == std::io::ErrorKind::TimedOut {
                atom_timeout()
            } else {
                classic_error_atom(&error)
            };
            let error = builder.atom(atom_error())?;
            let reason = builder.atom(reason)?;
            builder.tuple(&[error, reason])?
        }
        RecvIo::Data(Ok(mut data)) => {
            let header_len = header as usize;
            let payload = if binary_mode && header_len > 0 && header_len <= data.len() {
                if header_len <= 16 {
                    let mut prefix = [0_u8; 16];
                    prefix[..header_len].copy_from_slice(&data[..header_len]);
                    data.drain(..header_len);
                    let tail = builder.binary(data)?;
                    crate::selected_build::charlist_onto(builder, &prefix[..header_len], tail)?
                } else {
                    let tail = data.split_off(header_len);
                    let tail = builder.binary(tail)?;
                    crate::selected_build::charlist_onto(builder, &data, tail)?
                }
            } else {
                let as_binary = binary_mode && header == 0;
                selected_tcp_native_bytes(builder, data, as_binary)?
            };
            let ok = builder.atom(atom_ok())?;
            builder.tuple(&[ok, payload])?
        }
    };
    builder.select(result)
}

/// Raw descriptor receive payload view for direct off-VM term assembly.
#[doc(hidden)]
pub enum ClassicTcpRecvDirect<'a> {
    Data {
        bytes: &'a [u8],
        binary_mode: bool,
        header: u32,
    },
    Error(erly_symbols::Atom),
    Http,
}

/// Plain result of the original descriptor's accepted passive receive.
#[doc(hidden)]
pub struct ClassicTcpRecvResult {
    io: RecvIo,
    binary_mode: bool,
    header: u32,
}

impl ClassicTcpRecvResult {
    /// Inspect the retained payload without constructing a [`PreparedTermBuildPlan`].
    #[doc(hidden)]
    pub fn direct_view(&self) -> ClassicTcpRecvDirect<'_> {
        match &self.io {
            RecvIo::Data(Ok(bytes)) => ClassicTcpRecvDirect::Data {
                bytes,
                binary_mode: self.binary_mode,
                header: self.header,
            },
            RecvIo::Data(Err(error))
            | RecvIo::Http {
                parsed: Err(error), ..
            } => {
                let reason = if error.kind() == std::io::ErrorKind::TimedOut {
                    atom_timeout()
                } else {
                    classic_error_atom(error)
                };
                ClassicTcpRecvDirect::Error(reason)
            }
            RecvIo::Http { parsed: Ok(_), .. } => ClassicTcpRecvDirect::Http,
        }
    }

    /// Build a retryable raw inet_async result without consuming its host data.
    #[doc(hidden)]
    pub fn build_result<'build>(
        &self,
        builder: &mut dreamvm_term::TermBuilder<'build>,
    ) -> Result<dreamvm_term::BuiltTerm<'build>, dreamvm_term::RegionSetTermBuildRejection> {
        let payload = match &self.io {
            RecvIo::Http {
                binary,
                parsed: Ok(parsed),
            } => crate::selected_build::http(builder, parsed.clone(), *binary)?,
            RecvIo::Http {
                parsed: Err(error), ..
            }
            | RecvIo::Data(Err(error)) => {
                let reason = if error.kind() == std::io::ErrorKind::TimedOut {
                    atom_timeout()
                } else {
                    classic_error_atom(error)
                };
                return crate::selected_build::error(builder, reason);
            }
            RecvIo::Data(Ok(data)) => {
                if self.binary_mode {
                    let mut bytes = Vec::new();
                    bytes
                        .try_reserve_exact(data.len())
                        .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)?;
                    bytes.extend_from_slice(data);
                    crate::selected_build::binary_with_header(builder, bytes, self.header)?
                } else {
                    crate::selected_build::charlist(builder, data)?
                }
            }
        };
        crate::selected_build::ok_value(builder, payload)
    }
}

/// Frame bytes already read by the canonical input owner. This never borrows
/// or polls a second descriptor operation.
pub(crate) fn classic_tcp_passive_input(
    inner: &crate::resource::SocketInner,
    buffered: &mut Vec<u8>,
    bytes: &[u8],
    length: Option<usize>,
) -> Option<ClassicTcpRecvResult> {
    use std::sync::atomic::Ordering;
    if !bytes.is_empty() {
        buffered.extend_from_slice(bytes);
    }
    let _callback = inner
        .option_callback
        .lock()
        .expect("socket option callback mutex poisoned");
    let role = inner.role.lock().expect("TCP role mutex poisoned");
    let length = length.filter(|_| {
        *role == crate::resource::TcpRole::Connected
            && inner.active_budget.load(Ordering::SeqCst) == 0
    })?;
    let (packet, binary_mode, header, line_delimiter, packet_size) = inner.with_soft_opts(|opts| {
        (
            opts.packet.clone(),
            opts.binary_mode != 0,
            opts.header,
            opts.line_delimiter,
            opts.packet_size,
        )
    });
    let mode = FrameMode::from_packet_mode(&packet);
    let before = buffered.len();
    let frame: std::io::Result<Vec<u8>> = match &mode {
        None if buffered.is_empty() || (length != 0 && buffered.len() < length) => return None,
        None => {
            let take = if length == 0 { buffered.len() } else { length };
            Ok(buffered.drain(..take).collect())
        }
        Some(mode) => {
            let delimiter = if matches!(mode, FrameMode::Http { .. }) {
                b'\n'
            } else {
                line_delimiter
            };
            match crate::resource::try_extract_frame_limited(buffered, mode, delimiter, packet_size)
            {
                Ok(Some(frame)) => Ok(frame),
                Ok(None) => return None,
                Err(_) => {
                    buffered.clear();
                    Err(crate::resource::finish_classic_packet_too_large(inner))
                }
            }
        }
    };
    // Output admission takes history before role. The frame is fixed under
    // the current role, but its Stats update must follow that guard's release.
    drop(role);
    if frame.is_ok() {
        inner.stats.record_recv(before - buffered.len());
    }
    let io = match (mode, frame) {
        (Some(FrameMode::Http { binary }), Ok(line)) => {
            use crate::http_parser::{HttpState, parse_line};
            let state = if inner.http_state.load(Ordering::Relaxed) == 0 {
                HttpState::StartLine
            } else {
                HttpState::Header
            };
            let (parsed, next) = parse_line(&line, state);
            inner.http_state.store(
                match next {
                    HttpState::StartLine => 0,
                    HttpState::Header => 1,
                },
                Ordering::Relaxed,
            );
            crate::resource::record_passive_port_body(inner, line.len());
            RecvIo::Http {
                binary,
                parsed: Ok(parsed),
            }
        }
        (_, data) => {
            if let Ok(data) = &data {
                crate::resource::record_passive_port_body(inner, data.len());
            }
            RecvIo::Data(data)
        }
    };
    Some(ClassicTcpRecvResult {
        io,
        binary_mode,
        header,
    })
}

impl ClassicTcpRecvResult {
    pub(crate) fn input_error(inner: &crate::resource::SocketInner, error: std::io::Error) -> Self {
        let (binary_mode, header) =
            inner.with_soft_opts(|opts| (opts.binary_mode != 0, opts.header));
        Self {
            io: RecvIo::Data(Err(error)),
            binary_mode,
            header,
        }
    }
}

/// Original passive slot and current framing captured before host effects.
#[doc(hidden)]
pub struct PreparedClassicTcpReceive {
    permit: crate::passive_receive::PassiveReceivePermit,
    inner: crate::resource::SocketInner,
    frame_mode: Option<FrameMode>,
    length: usize,
    timeout: Option<u64>,
    binary_mode: bool,
    header: u32,
}

impl PreparedClassicTcpReceive {
    async fn receive(self) -> ClassicTcpRecvResult {
        let Self {
            permit,
            inner,
            frame_mode,
            length,
            timeout,
            binary_mode,
            header,
        } = self;
        let io = classic_tcp_receive_io(inner, frame_mode, length, timeout).await;
        // The descriptor slot follows actual I/O, not the waiting caller.
        drop(permit);
        ClassicTcpRecvResult {
            io,
            binary_mode,
            header,
        }
    }

    /// Drive only the original descriptor operation, with no caller heap roots.
    pub fn start(self) -> impl std::future::Future<Output = ClassicTcpRecvResult> + Send {
        self.receive()
    }
}

async fn classic_tcp_receive_io(
    inner: crate::resource::SocketInner,
    frame_mode: Option<FrameMode>,
    length: usize,
    timeout: Option<u64>,
) -> RecvIo {
    let receive = async {
        if let Some(frame) = frame_mode
            .as_ref()
            .and_then(|mode| crate::resource::try_buffered_frame(&inner, mode))
        {
            return RecvIo::Data(Ok(frame));
        }
        let io = async {
            match frame_mode {
                Some(FrameMode::Http { binary }) => RecvIo::Http {
                    binary,
                    parsed: socket_recv_http(&inner).await,
                },
                Some(mode) => RecvIo::Data(socket_recv_framed(&inner, mode).await),
                None => RecvIo::Data(socket_recv(&inner, length).await),
            }
        };
        tokio::select! {
            io = io => io,
            () = crate::resource::socket_closed_signal(&inner) => {
                RecvIo::Data(Err(crate::resource::socket_closed_error()))
            }
        }
    };
    match timeout {
        None => receive.await,
        Some(ms) => {
            match tokio::time::timeout(std::time::Duration::from_millis(ms), receive).await {
                Ok(io) => io,
                Err(_) => RecvIo::Data(Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timeout",
                ))),
            }
        }
    }
}

/// Largest `Length` a passive receive accepts; OTP's `TCP_MAX_PACKET_SIZE`.
const TCP_MAX_PACKET_SIZE: usize = 0x400_0000;

fn validate_classic_tcp_receive(
    socket: &Resource<SocketState>,
    length: Option<i32>,
) -> Result<(crate::resource::SocketInner, Option<FrameMode>, bool, u32), erly_symbols::Atom> {
    let (inner, packet, binary_mode, header) = socket
        .with_value(|state| {
            let soft = state.soft_opts();
            (
                state.clone_inner(),
                soft.packet,
                soft.binary_mode != 0,
                soft.header,
            )
        })
        .map_err(|_| atom_closed())?;
    if *inner.role.lock().expect("TCP role mutex poisoned") != crate::resource::TcpRole::Connected {
        return Err(erly_symbols::Atom::known(
            inner.take_delayed_read_reason().unwrap_or("enotconn"),
        ));
    }
    let frame_mode = FrameMode::from_packet_mode(&packet);
    if inner
        .active_budget
        .load(std::sync::atomic::Ordering::SeqCst)
        != 0
    {
        return Err(atom_einval());
    }
    let length = length.ok_or_else(atom_einval)?;
    if length != 0 && frame_mode.is_some() {
        return Err(atom_einval());
    }
    if length > TCP_MAX_PACKET_SIZE as i32 {
        return Err(erly_symbols::Atom::known("enomem"));
    }
    Ok((inner, frame_mode, binary_mode, header))
}

/// Validated canonical RECV data, without a native receive or selection owner.
#[doc(hidden)]
pub struct ClassicTcpReceiveRequest {
    length: usize,
    timeout: Option<u64>,
}

impl ClassicTcpReceiveRequest {
    /// Original requested byte count; zero requests one available packet.
    #[must_use]
    pub fn length(&self) -> usize {
        self.length
    }

    /// Original timeout, armed by the bank at its actual first attempt.
    #[must_use]
    pub fn timeout(&self) -> Option<u64> {
        self.timeout
    }
}

pub(crate) fn prepare_banked_classic_tcp_receive(
    socket: &Resource<SocketState>,
    data: &[u8],
) -> Result<ClassicTcpReceiveRequest, erly_symbols::Atom> {
    let length =
        (data.len() == 8).then(|| i32::from_be_bytes([data[4], data[5], data[6], data[7]]));
    let _ = validate_classic_tcp_receive(socket, length)?;
    let length = length.expect("validated original RECV width");
    let length = if length <= 0 { 0 } else { length as usize };
    let timeout = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
    let timeout = (timeout != u32::MAX).then_some(u64::from(timeout));
    Ok(ClassicTcpReceiveRequest { length, timeout })
}

pub(crate) fn prepare_classic_tcp_receive(
    socket: &Resource<SocketState>,
    length: i32,
    timeout: Option<u64>,
) -> Result<PreparedClassicTcpReceive, erly_symbols::Atom> {
    let (inner, frame_mode, binary_mode, header) =
        validate_classic_tcp_receive(socket, Some(length))?;
    let length = if length <= 0 { 0 } else { length as usize };
    let permit = inner
        .passive_receive
        .acquire()
        .ok_or_else(|| erly_symbols::Atom::known("ealready"))?;
    let permit = permit.select_descriptor(&inner.socket_fd);
    Ok(PreparedClassicTcpReceive {
        permit,
        inner,
        frame_mode,
        length,
        timeout,
        binary_mode,
        header,
    })
}

fn selected_tcp_recv_terminal<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    io: RecvIo,
    binary_mode: bool,
    header: u32,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        selected_tcp_native_recv(builder, io, binary_mode, header)
    })
    .unwrap_or_else(|failure| selected_tcp_raise(call, selected_tcp_install_exception(failure)))
}

pub(crate) fn decode_tcp_recv_length_i32(
    value: &dreamvm_term::RegionSetTermRef<'_>,
) -> Result<i32, ExceptionSpec> {
    if let Some(small) = value.as_small() {
        if small < 0 {
            return Err(ExceptionSpec::Badarg);
        }
        return Ok((small as u32) as i32);
    }
    match value.integer_sign_magnitude() {
        Ok(dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(magnitude)) => {
            Ok((magnitude as u32) as i32)
        }
        Ok(dreamvm_term::RegionSetIntegerSignMagnitude::Negative(_))
        | Ok(dreamvm_term::RegionSetIntegerSignMagnitude::NegativeOverflow)
        | Ok(dreamvm_term::RegionSetIntegerSignMagnitude::Float)
        | Ok(dreamvm_term::RegionSetIntegerSignMagnitude::NotInteger) => Err(ExceptionSpec::Badarg),
        Ok(dreamvm_term::RegionSetIntegerSignMagnitude::PositiveOverflow) => {
            match value.as_number() {
                Ok(Some(dreamvm_term::RegionSetNumber::BigInt(bigint))) => {
                    let (_, digits) = bigint.to_u32_digits();
                    let low = digits.first().copied().unwrap_or(0);
                    Ok(low as i32)
                }
                _ => Err(ExceptionSpec::Badarg),
            }
        }
        Err(_) => Err(ExceptionSpec::Badarg),
    }
}

fn selected_tcp_recv_length(value: TermRef<'_>) -> Result<i32, ExceptionSpec> {
    value.with_joined(decode_tcp_recv_length_i32)
}

fn selected_tcp_recv<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    length: i32,
    timeout: Option<u64>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, selected_tcp_socket_input) {
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::Live {
            resource,
            identity: _identity,
        }))) => resource,
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::UnresolvedPort(_)))) => {
            return dreamvm_bif_traits::NativeOutcome::NotHandled;
        }
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::ClosedPort(_port)))) => {
            return selected_tcp_error(call, args, atom_closed());
        }
        Ok(Ok(None)) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(socket) = lookup_socket(&resource) else {
        return selected_tcp_data_path_terminal(call, args, &resource);
    };
    let PreparedClassicTcpReceive {
        permit,
        inner,
        frame_mode,
        length,
        timeout,
        binary_mode,
        header,
    } = match prepare_classic_tcp_receive(&socket, length, timeout) {
        Ok(prepared) => prepared,
        Err(reason) => return selected_tcp_error(call, args, reason),
    };
    if let Some(frame) = frame_mode
        .as_ref()
        .and_then(|mode| crate::resource::try_buffered_frame(&inner, mode))
    {
        return selected_tcp_recv_terminal(
            call,
            args,
            RecvIo::Data(Ok(frame)),
            binary_mode,
            header,
        );
    }
    match crate::passive_receive::trap_receive(
        permit,
        classic_tcp_receive_io(inner, frame_mode, length, timeout),
        || RecvIo::Data(Err(crate::resource::socket_closed_error())),
        move |io| {
            Box::new(SelectedTcpRecvResume {
                io,
                binary_mode,
                header,
            })
        },
        move || {
            Box::new(SelectedTcpRecvResume {
                io: RecvIo::Data(Err(crate::resource::socket_closed_error())),
                binary_mode,
                header,
            })
        },
    ) {
        Ok(InetTrapAdmission::Immediate(io)) => {
            selected_tcp_recv_terminal(call, args, io, binary_mode, header)
        }
        Ok(InetTrapAdmission::Trap(future)) => {
            dreamvm_bif_traits::NativeOutcome::TrapFuture(future)
        }
        Err(InetTrapAdmissionError::NoRuntime) => {
            selected_tcp_raise(call, ExceptionSpec::NoRuntime)
        }
        Err(InetTrapAdmissionError::Storage) => {
            selected_tcp_raise(call, ExceptionSpec::SystemLimit)
        }
    }
}

#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "recv", arity = 2, cost = 20)]
pub fn bif_recv_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let length = match args.with_term_ref(1, selected_tcp_recv_length) {
        Ok(Ok(length)) => length,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    selected_tcp_recv(call, args, length, None)
}

#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "recv", arity = 3, cost = 20)]
pub fn bif_recv_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let length = match args.with_term_ref(1, selected_tcp_recv_length) {
        Ok(Ok(length)) => length,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let timeout = match args.with_term_ref(2, selected_tcp_accept_timeout) {
        Ok(Ok(timeout)) => timeout,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    selected_tcp_recv(call, args, length, timeout)
}

// ---------------------------------------------------------------------------
// gen_tcp:close/1
// ---------------------------------------------------------------------------

/// Selected `gen_tcp:close/1` terminal. The exact resource allocation stays
/// retained until the synchronous close and registry retirement complete.

#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "close", arity = 1, cost = 5)]
pub fn bif_close_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if matches!(
        args.with_term_ref(0, |value| value.as_port()),
        Ok(Ok(Some(_)))
    ) {
        return dreamvm_bif_traits::NativeOutcome::NotHandled;
    }
    let resource = args.with_term_ref(0, |socket| match socket.with_resource(|_| ()) {
        Ok(Some(())) => socket.retain_resource(),
        Ok(None) => Ok(None),
        Err(failure) => Err(failure),
    });
    let resource = match resource {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_tcp_close_raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_tcp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_tcp_close_raise(call, ExceptionSpec::RustPanic),
    };

    let Some(monitors) = crate::monitor::snapshot_current_monitor_registry() else {
        return selected_tcp_close_raise(call, ExceptionSpec::RustPanic);
    };
    let outcome = match call.return_atom(args, erly_symbols::Atom::known("ok")) {
        Ok(outcome) => outcome,
        Err(_) => return selected_tcp_close_raise(call, ExceptionSpec::SystemLimit),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        close_selected_tcp_resource(&resource, &monitors);
    }
    outcome
}

fn selected_tcp_close_raise<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("one selected inet BIF installs at most one terminal")
}

#[cfg(test)]
pub(crate) fn test_close_tcp_resource(resource: &dreamvm_term::ResourceRef) {
    let monitors = crate::monitor::snapshot_current_monitor_registry()
        .expect("test fixture installs its VM monitor registry");
    close_selected_tcp_resource(resource, &monitors);
}

fn close_selected_tcp_resource(
    resource: &dreamvm_term::ResourceRef,
    monitors: &crate::monitor::InetMonitorRegistry,
) {
    let key = resource.as_ptr() as usize;
    let registry = current_or_standalone_tcp_registry();
    if let Some((inner, delivery_id)) = registry.socket(key).and_then(|socket| {
        socket
            .with_value(|state| (state.clone_inner(), state.delivery_id()))
            .ok()
    }) {
        if let Some(delivery_id) = delivery_id {
            socket_delivery::deregister(delivery_id);
        }
        socket_close(&inner);
        registry.remove_socket(key);
        mark_closed(resource);
        notify_socket_down_atom(monitors, key, "normal");
        return;
    }
    if let Some(cell) = registry
        .listener(key)
        .and_then(|listener| listener.with_value(|state| state.clone_inner()).ok())
    {
        listener_close(&cell);
        registry.remove_listener(key);
        mark_closed(resource);
        notify_socket_down_atom(monitors, key, "normal");
    }
}

// gen_tcp:shutdown/2

fn selected_tcp_shutdown_how(value: TermRef<'_>) -> Result<std::net::Shutdown, ExceptionSpec> {
    match selected_tcp_atom(value)?.as_ref().map(|atom| atom.as_str()) {
        Some("read") => Ok(std::net::Shutdown::Read),
        Some("write") => Ok(std::net::Shutdown::Write),
        Some("read_write") => Ok(std::net::Shutdown::Both),
        _ => Err(ExceptionSpec::FunctionClause),
    }
}

#[dreamvm_bif_macro::bif(module = "gen_tcp", name = "shutdown", arity = 2, cost = 5)]
pub fn bif_shutdown_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, selected_tcp_socket_input) {
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::Live {
            resource,
            identity: _identity,
        }))) => resource,
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::UnresolvedPort(_)))) => {
            return dreamvm_bif_traits::NativeOutcome::NotHandled;
        }
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::ClosedPort(_port)))) => {
            return selected_tcp_error(call, args, atom_closed());
        }
        Ok(Ok(None)) => return selected_tcp_raise(call, ExceptionSpec::FunctionClause),
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let how = match args.with_term_ref(1, selected_tcp_shutdown_how) {
        Ok(Ok(how)) => how,
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    if lookup_listener(&resource).is_some() {
        return selected_tcp_error(call, args, atom_enotconn());
    }
    let Some(socket) = lookup_socket(&resource) else {
        return selected_tcp_error(call, args, atom_closed());
    };
    let inner = match socket.with_value(|state| state.clone_inner()) {
        Ok(inner) => inner,
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
    };
    match socket_shutdown(&inner, how) {
        Ok(()) => call.return_atom(args, atom_ok()).unwrap_or_else(|failure| {
            selected_tcp_raise(call, selected_tcp_install_exception(failure))
        }),
        Err(_) => selected_tcp_error(call, args, atom_closed()),
    }
}

// ---------------------------------------------------------------------------
// inet:close/1
// ---------------------------------------------------------------------------

/// Close a classic inet resource after its `ok` terminal is installed.
/// `prim_inet:close/1` accepts a closed port and catches a repeated close;
/// a value that is not port-shaped reaches its function clause instead.

#[dreamvm_bif_macro::bif(module = "inet", name = "close", arity = 1, cost = 5)]
pub fn bif_inet_close_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if matches!(
        args.with_term_ref(0, |value| value.as_port()),
        Ok(Ok(Some(_)))
    ) {
        return dreamvm_bif_traits::NativeOutcome::NotHandled;
    }
    let resource = match args.with_term_ref(0, selected_tcp_resource_arg) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_tcp_raise(call, ExceptionSpec::FunctionClause),
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let Some(monitors) = crate::monitor::snapshot_current_monitor_registry() else {
        return selected_tcp_close_raise(call, ExceptionSpec::RustPanic);
    };
    let outcome = match call.return_atom(args, atom_ok()) {
        Ok(outcome) => outcome,
        Err(failure) => return selected_tcp_raise(call, selected_tcp_install_exception(failure)),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
        if crate::udp::is_live_udp_socket(&resource) {
            crate::udp::close_selected_udp_resource(&resource, &monitors);
        } else {
            close_selected_tcp_resource(&resource, &monitors);
        }
    }
    outcome
}

// ---------------------------------------------------------------------------
// Owner-EOL cleanup (process exit)
// ---------------------------------------------------------------------------

/// Close and deregister every TCP socket and listener owned by `owner`,
/// retaining its immutable exit reason for socket monitors and returning the
/// number of resources released. Native backing closes synchronously without
/// requiring an entered Tokio runtime.
///
/// Called from the scheduler's process-exit path (the same site as
/// `dreamvm_port::PortTable::close_ports_for_owner`) when a process dies. A
/// process that opened a socket or listener and exits *without* calling
/// `gen_tcp:close/1` (a crash, an `exit/2`, a kill signal, a link-propagated
/// exit) would otherwise leak the OS fd, the `SocketState`/`ListenerState`, and
/// -- for an active socket -- its `socket_delivery` reader task forever, because
/// the resource tables hold a `Resource<T>` clone that the GC's
/// last-reference drop hook (correctly) never collects while the table entry is
/// live. This sweep is the missing `erts_do_exit_process` socket release that
/// ports already have.
///
/// For each matching entry it: deregisters active-mode delivery (dropping the
/// channel so the reader task stops), closes the fd via the inner halves (the
/// same path as `gen_tcp:close/1`), and removes the table entry. The table entry
/// removal drops the table's `Resource<T>` clone, so the genuinely-last user
/// term can then be collected normally.
///
/// ## Leak-direction safety
///
/// - A socket the user already closed via `gen_tcp:close/1` is no longer in the
///   table, so the sweep does not find it (no double-close). The underlying
///   `socket_close` / `listener_close` are idempotent regardless.
/// - Only entries whose recorded owner equals `owner` are touched. A connection
///   socket handed to another process via `controlling_process/2` has its owner
///   re-targeted, so the *original* (accepting) process's exit does not close
///   it -- the new owner keeps it open. This is exactly the Bandit /
///   Thousand-Island handoff: the acceptor exiting must not tear down a live
///   connection.
///
/// ## Performance
///
/// O(n) scan of each table per process exit (n = live sockets + listeners),
/// because the tables are keyed by `Arc` pointer, not by owner. An owner-to-key
/// index is warranted only if exit-time scans show up in a profile.
///
/// OTP: `erts/emulator/beam/erl_process.c` `erts_do_exit_process` ->
/// driver/port release; sockets follow the same owner-release discipline.
///
/// # Panics
///
/// Panics if `registry`'s socket or listener mutex is poisoned.
pub fn close_owned_sockets_for_owner_with_owned_reason(
    registry: &TcpRegistry,
    monitor_registry: &crate::monitor::InetMonitorRegistry,
    owner: &dreamvm_term::Pid,
    reason: &dreamvm_term::OwnedTerm,
) -> usize {
    let mut closed = 0usize;

    // Sockets: collect (key, inner-handle, delivery_id) for owner matches under
    // the lock, then close + remove. Snapshot first so the table lock is
    // not held across the close operations.
    let socket_victims: Vec<(usize, dreamvm_term::ResourceRef, SocketInner, Option<u64>)> =
        registry
            .sockets
            .lock()
            .expect("TCP socket registry poisoned")
            .iter()
            .filter_map(|(key, res)| {
                res.with_value(|ss| {
                    if ss.owner().as_ref() == Some(owner) {
                        Some((
                            *key,
                            res.as_resource_ref(),
                            ss.clone_inner(),
                            ss.delivery_id(),
                        ))
                    } else {
                        None
                    }
                })
                .ok()
                .flatten()
            })
            .collect();

    for (key, rref, inner, delivery_id) in socket_victims {
        if let Some(id) = delivery_id {
            socket_delivery::deregister(id);
        }
        socket_close(&inner);
        registry.remove_socket(key);
        mark_closed(&rref);
        notify_retained_socket_down(monitor_registry, key, reason);
        closed += 1;
    }

    // Listeners: same shape, no delivery registration to clear.
    let listener_victims: Vec<(usize, dreamvm_term::ResourceRef, ListenerCell, Endpoint)> =
        registry
            .listeners
            .lock()
            .expect("TCP listener registry poisoned")
            .iter()
            .filter_map(|(key, res)| {
                res.with_value(|ls| {
                    if ls.owner().as_ref() == Some(owner) {
                        Some((
                            *key,
                            res.as_resource_ref(),
                            ls.clone_inner(),
                            ls.local_addr(),
                        ))
                    } else {
                        None
                    }
                })
                .ok()
                .flatten()
            })
            .collect();

    for (key, rref, cell, local_addr) in listener_victims {
        tracing::trace!(
            target: "dreamvm_bif_inet::listener_close",
            pid = ?owner,
            port = local_addr.port(),
            kind = "tcp",
            site = "owner_eol",
            "listener_close",
        );
        listener_close(&cell);
        registry.remove_listener(key);
        mark_closed(&rref);
        notify_retained_socket_down(monitor_registry, key, reason);
        closed += 1;
    }

    closed
}

// ---------------------------------------------------------------------------
// inet:setopts/2
// ---------------------------------------------------------------------------

pub(crate) enum SelectedInetSetOpt {
    Action(SetoptsEntry),
    Kernel(ConnectKernelOpt, Option<SoftOptSet>),
    Sctp(crate::sctp_opts::SelectedOpenOption),
    Udp(crate::udp::SelectedUdpSetOpt),
}

fn selected_inet_ip_tuple(value: TermRef<'_>) -> Result<IpAddr, ExceptionSpec> {
    match selected_tcp_projection(value.tuple_arity())? {
        Some(4) => {
            let mut octets = [0u8; 4];
            for (index, octet) in octets.iter_mut().enumerate() {
                *octet = selected_tcp_field(value, index, |part| {
                    u8::try_from(part.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                        .map_err(|_| ExceptionSpec::ExitBadarg)
                })?;
            }
            Ok(IpAddr::V4(Ipv4Addr::from(octets)))
        }
        Some(8) => {
            let mut segments = [0u16; 8];
            for (index, segment) in segments.iter_mut().enumerate() {
                *segment = selected_tcp_field(value, index, |part| {
                    u16::try_from(part.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                        .map_err(|_| ExceptionSpec::ExitBadarg)
                })?;
            }
            Ok(IpAddr::V6(Ipv6Addr::from(segments)))
        }
        _ => Err(ExceptionSpec::ExitBadarg),
    }
}

fn selected_inet_membership(
    value: TermRef<'_>,
) -> Result<crate::udp::SelectedUdpMembership, ExceptionSpec> {
    let arity = selected_tcp_projection(value.tuple_arity())?.ok_or(ExceptionSpec::ExitBadarg)?;
    if !matches!(arity, 2 | 3) {
        return Err(ExceptionSpec::ExitBadarg);
    }
    let group = selected_tcp_field(value, 0, selected_inet_ip_tuple)?;
    let index = if arity == 3 {
        selected_tcp_field(value, 2, |part| {
            part.as_small().ok_or(ExceptionSpec::ExitBadarg)
        })? as u32
    } else {
        0
    };
    match group {
        IpAddr::V4(group) => {
            let interface = selected_tcp_field(value, 1, |part| {
                if selected_tcp_atom(part)?.is_some_and(|atom| atom.as_str() == "any") {
                    return Ok(Ipv4Addr::UNSPECIFIED);
                }
                match selected_inet_ip_tuple(part)? {
                    IpAddr::V4(ip) => Ok(ip),
                    IpAddr::V6(_) => Err(ExceptionSpec::ExitBadarg),
                }
            })?;
            Ok(crate::udp::SelectedUdpMembership::V4 {
                group,
                interface,
                index,
            })
        }
        IpAddr::V6(group) if arity == 2 => {
            let index = selected_tcp_field(value, 1, |part| {
                part.as_small().ok_or(ExceptionSpec::ExitBadarg)
            })? as u32;
            Ok(crate::udp::SelectedUdpMembership::V6 { group, index })
        }
        IpAddr::V6(_) => Err(ExceptionSpec::ExitBadarg),
    }
}

fn selected_inet_setopt(
    option: TermRef<'_>,
    is_sctp: bool,
) -> Result<SelectedInetSetOpt, ExceptionSpec> {
    use SelectedInetSetOpt as Opt;
    if let Some(atom) = selected_tcp_atom(option)? {
        return match atom.as_str() {
            "binary" => Ok(Opt::Action(SetoptsEntry::Soft(SoftOptSet::BinaryMode(
                true,
            )))),
            "list" => Ok(Opt::Action(SetoptsEntry::Soft(SoftOptSet::BinaryMode(
                false,
            )))),
            _ => Err(ExceptionSpec::ExitBadarg),
        };
    }
    let arity = selected_tcp_projection(option.tuple_arity())?.ok_or(ExceptionSpec::ExitBadarg)?;
    if arity == 4 {
        let name = selected_tcp_field(option, 0, |value| {
            selected_tcp_atom(value)?.ok_or(ExceptionSpec::ExitBadarg)
        })?;
        if name.as_str() != "raw" {
            return Err(ExceptionSpec::ExitBadarg);
        }
        let level = selected_tcp_field(option, 1, |value| {
            i32::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                .map_err(|_| ExceptionSpec::ExitBadarg)
        })?;
        let optname = selected_tcp_field(option, 2, |value| {
            i32::try_from(value.as_small().ok_or(ExceptionSpec::ExitBadarg)?)
                .map_err(|_| ExceptionSpec::ExitBadarg)
        })?;
        let value = selected_tcp_field(option, 3, |value| {
            selected_tcp_projection(value.as_binary_bytes())?.ok_or(ExceptionSpec::ExitBadarg)
        })?;
        return Ok(Opt::Kernel(
            ConnectKernelOpt::Raw {
                level,
                optname,
                value,
            },
            None,
        ));
    }
    if arity != 2 {
        return Err(ExceptionSpec::ExitBadarg);
    }
    let name = selected_tcp_field(option, 0, |value| {
        selected_tcp_atom(value)?.ok_or(ExceptionSpec::ExitBadarg)
    })?;
    selected_tcp_field(option, 1, |value| {
        let atom = selected_tcp_atom(value)?;
        let atom_name = atom.as_ref().map(|atom| atom.as_str());
        let number = value.as_small();
        let bool_value = match atom_name {
            Some("true") => Some(true),
            Some("false") => Some(false),
            _ => None,
        };
        let uint = || number.and_then(|number| u32::try_from(number).ok());
        let boolean = || bool_value.ok_or(ExceptionSpec::ExitBadarg);
        let unsigned = || uint().ok_or(ExceptionSpec::ExitBadarg);
        let soft = |value| Ok(Opt::Action(SetoptsEntry::Soft(value)));
        let kernel = |value, soft| Ok(Opt::Kernel(value, soft));
        match name.as_str() {
            "active" => match atom_name {
                Some("false") => Ok(Opt::Action(SetoptsEntry::Active(ParsedActiveOpt::Mode(
                    ActiveMode::Passive,
                )))),
                Some("true") => Ok(Opt::Action(SetoptsEntry::Active(ParsedActiveOpt::Mode(
                    ActiveMode::True,
                )))),
                Some("once") => Ok(Opt::Action(SetoptsEntry::Active(ParsedActiveOpt::Mode(
                    ActiveMode::Once,
                )))),
                _ => match number {
                    Some(number @ -32768..=32767) => Ok(Opt::Action(SetoptsEntry::Active(
                        ParsedActiveOpt::Delta(number as i16),
                    ))),
                    _ => Err(ExceptionSpec::ExitBadarg),
                },
            },
            "mode" => soft(SoftOptSet::BinaryMode(match atom_name {
                Some("binary") => true,
                Some("list") => false,
                _ => return Err(ExceptionSpec::ExitBadarg),
            })),
            "packet" => {
                let packet = match (number, atom_name) {
                    (Some(size @ (0 | 1 | 2 | 4)), _) => PacketMode::Size(size as u8),
                    (_, Some(name))
                        if matches!(
                            name,
                            "raw"
                                | "sunrm"
                                | "asn1"
                                | "cdr"
                                | "fcgi"
                                | "line"
                                | "tpkt"
                                | "http"
                                | "httph"
                                | "http_bin"
                                | "httph_bin"
                                | "ssl"
                                | "ssl_tls"
                        ) =>
                    {
                        let mut owned = String::new();
                        owned
                            .try_reserve(name.len())
                            .map_err(|_| ExceptionSpec::SystemLimit)?;
                        owned.push_str(name);
                        PacketMode::Named(owned)
                    }
                    _ => return Err(ExceptionSpec::ExitBadarg),
                };
                soft(SoftOptSet::Packet(packet))
            }
            "send_timeout" => Ok(Opt::Action(SetoptsEntry::SendTimeout(match number {
                Some(ms) if ms >= 0 => Some(ms as u64),
                None if atom_name == Some("infinity") => None,
                _ => return Err(ExceptionSpec::ExitBadarg),
            }))),
            "send_timeout_close" => Ok(Opt::Action(SetoptsEntry::SendTimeoutClose(i32::from(
                boolean()?,
            )))),
            "exit_on_close" => Ok(Opt::Action(SetoptsEntry::ExitOnClose(
                i32::from(boolean()?),
            ))),
            "buffer" => soft(SoftOptSet::Buffer(unsigned()?)),
            "packet_size" => soft(SoftOptSet::PacketSize(unsigned()?)),
            "header" => soft(SoftOptSet::Header(unsigned()?)),
            "line_delimiter" => soft(SoftOptSet::LineDelimiter(
                u8::try_from(number.ok_or(ExceptionSpec::ExitBadarg)?)
                    .map_err(|_| ExceptionSpec::ExitBadarg)?,
            )),
            "deliver" => soft(SoftOptSet::Deliver(match atom_name {
                Some("term") => true,
                Some("port") => false,
                _ => return Err(ExceptionSpec::ExitBadarg),
            })),
            "high_watermark" => soft(SoftOptSet::HighWatermark(unsigned()?)),
            "low_watermark" => soft(SoftOptSet::LowWatermark(unsigned()?)),
            "high_msgq_watermark" => soft(SoftOptSet::HighMsgqWatermark(unsigned()? as usize)),
            "low_msgq_watermark" => soft(SoftOptSet::LowMsgqWatermark(unsigned()? as usize)),
            "read_packets" => soft(SoftOptSet::ReadPackets(unsigned()?)),
            "show_econnreset" => soft(SoftOptSet::ShowEconnreset(boolean()?)),
            "read_ahead" => soft(SoftOptSet::ReadAhead(boolean()?)),
            "debug" => soft(SoftOptSet::Debug(boolean()?)),
            "delay_send" => soft(SoftOptSet::DelaySend(boolean()?)),
            "non_block_send" => {
                boolean()?;
                Ok(Opt::Action(SetoptsEntry::Other))
            }
            "recbuf" => {
                let bytes = unsigned()?;
                kernel(
                    ConnectKernelOpt::RecvBuffer(bytes as usize),
                    Some(SoftOptSet::RecbufHint(bytes)),
                )
            }
            "sndbuf" => kernel(ConnectKernelOpt::SendBuffer(unsigned()? as usize), None),
            "priority" => {
                let priority = i32::try_from(number.ok_or(ExceptionSpec::ExitBadarg)?)
                    .map_err(|_| ExceptionSpec::ExitBadarg)?;
                kernel(
                    ConnectKernelOpt::Priority(priority),
                    Some(SoftOptSet::Priority(priority)),
                )
            }
            "user_timeout" => {
                let value = unsigned()?;
                kernel(
                    ConnectKernelOpt::UserTimeout(value),
                    Some(SoftOptSet::UserTimeout(value)),
                )
            }
            "nopush" => {
                let value = boolean()?;
                kernel(
                    ConnectKernelOpt::NoPush(value),
                    Some(SoftOptSet::Nopush(value)),
                )
            }
            "nodelay" => kernel(ConnectKernelOpt::NoDelay(boolean()?), None),
            "keepalive" => kernel(ConnectKernelOpt::KeepAlive(boolean()?), None),
            "reuseaddr" => kernel(ConnectKernelOpt::ReuseAddr(boolean()?), None),
            "reuseport" | "reuseport_lb" => kernel(ConnectKernelOpt::ReusePort(boolean()?), None),
            "exclusiveaddruse" => {
                boolean()?;
                Ok(Opt::Action(SetoptsEntry::Other))
            }
            #[cfg(any(target_os = "linux", target_os = "android"))]
            "bind_to_device" => {
                let raw = selected_tcp_projection(value.as_binary_bytes())?
                    .ok_or(ExceptionSpec::ExitBadarg)?;
                if raw.len() > libc::IFNAMSIZ {
                    return Err(ExceptionSpec::ExitBadarg);
                }
                let mut bytes = Vec::new();
                bytes
                    .try_reserve_exact(libc::IFNAMSIZ)
                    .map_err(|_| ExceptionSpec::SystemLimit)?;
                bytes.resize(libc::IFNAMSIZ, 0);
                bytes[..raw.len()].copy_from_slice(&raw);
                kernel(ConnectKernelOpt::BindToDevice(bytes), None)
            }
            "dontroute" => kernel(ConnectKernelOpt::DontRoute(boolean()?), None),
            "broadcast" => kernel(ConnectKernelOpt::Broadcast(boolean()?), None),
            "ipv6_v6only" => kernel(ConnectKernelOpt::Ipv6Only(boolean()?), None),
            "recvtos" => kernel(ConnectKernelOpt::RecvTos(boolean()?), None),
            "recvtclass" => kernel(ConnectKernelOpt::RecvTclass(boolean()?), None),
            "recvttl" => kernel(ConnectKernelOpt::RecvTtl(boolean()?), None),
            "tos" => kernel(ConnectKernelOpt::Tos(unsigned()?), None),
            "tclass" => kernel(ConnectKernelOpt::Tclass(unsigned()?), None),
            "ttl" => kernel(ConnectKernelOpt::Ttl(unsigned()?), None),
            "keepcnt" => kernel(ConnectKernelOpt::KeepCount(unsigned()?), None),
            "keepidle" => kernel(ConnectKernelOpt::KeepIdle(unsigned()?), None),
            "keepintvl" => kernel(ConnectKernelOpt::KeepInterval(unsigned()?), None),
            "linger" => {
                if selected_tcp_projection(value.tuple_arity())? != Some(2) {
                    return Err(ExceptionSpec::ExitBadarg);
                }
                let on = selected_tcp_field(value, 0, selected_tcp_bool)?;
                let seconds = selected_tcp_field(value, 1, selected_tcp_u32)?;
                kernel(ConnectKernelOpt::Linger(on, seconds), None)
            }
            "multicast_ttl" => Ok(Opt::Udp(crate::udp::SelectedUdpSetOpt::MulticastTtl(
                number.ok_or(ExceptionSpec::ExitBadarg)? as u32,
            ))),
            "multicast_loop" => Ok(Opt::Udp(crate::udp::SelectedUdpSetOpt::MulticastLoop(
                boolean()?,
            ))),
            "multicast_if" => {
                let encoded = if let Some(index) = number {
                    index as u32
                } else {
                    match selected_inet_ip_tuple(value)? {
                        IpAddr::V4(ip) => u32::from_be_bytes(ip.octets()),
                        IpAddr::V6(_) => return Err(ExceptionSpec::ExitBadarg),
                    }
                };
                Ok(Opt::Udp(crate::udp::SelectedUdpSetOpt::MulticastIf(
                    encoded,
                )))
            }
            "add_membership" | "drop_membership" => {
                Ok(Opt::Udp(crate::udp::SelectedUdpSetOpt::Membership {
                    join: name.as_str() == "add_membership",
                    membership: selected_inet_membership(value)?,
                }))
            }
            name if name.starts_with("sctp_") && is_sctp => {
                crate::sctp_opts::selected_open_option(name, value)
                    .map(Opt::Sctp)
                    .map_err(|error| match error {
                        ExceptionSpec::Badarg | ExceptionSpec::ExitBadarg => {
                            ExceptionSpec::ExitBadarg
                        }
                        error => error,
                    })
            }
            // The remaining OTP option families need descriptor-specific
            // selected effects; this checkpoint rejects them visibly.
            _ => Err(ExceptionSpec::ExitBadarg),
        }
    })
}

fn selected_inet_setopts_list(
    value: TermRef<'_>,
    is_sctp: bool,
) -> Result<Vec<SelectedInetSetOpt>, ExceptionSpec> {
    let mut entries = Vec::new();
    let mut failure = None;
    let end = selected_tcp_projection(value.visit_list(usize::MAX, |item| {
        match item {
            TermRefListItem::Element(option) => match selected_inet_setopt(option, is_sctp) {
                Ok(entry) => {
                    if entries.try_reserve(1).is_err() {
                        failure = Some(ExceptionSpec::SystemLimit);
                    } else {
                        entries.push(entry);
                    }
                }
                Err(error) => failure = Some(error),
            },
            TermRefListItem::ImproperTail(_) => failure = Some(ExceptionSpec::FunctionClause),
        }
        failure.is_none()
    }))?;
    if let Some(failure) = failure {
        return Err(failure);
    }
    if matches!(end, RegionSetListVisit::Proper { .. }) {
        Ok(entries)
    } else {
        Err(ExceptionSpec::FunctionClause)
    }
}

pub(crate) fn selected_tcp_setopt_apply(
    resource: &dreamvm_term::ResourceRef,
    option: &SelectedInetSetOpt,
) -> Result<(), erly_symbols::Atom> {
    // Preserve rejection of non-stream options before resource qualification.
    if matches!(
        option,
        SelectedInetSetOpt::Sctp(_) | SelectedInetSetOpt::Udp(_)
    ) {
        return Err(atom_einval());
    }
    let socket = lookup_socket(resource);
    let listener = if socket.is_none() {
        lookup_listener(resource)
    } else {
        None
    };
    tcp_setopt_from_original(
        resource,
        &socket_delivery::current_or_fallback(),
        socket.as_ref(),
        listener.as_ref(),
        option,
    )
}

/// Input work selected by one successful raw TCP SETOPTS callback.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum ClassicTcpSetoptsInput {
    /// Reframe retained bytes without selecting or reading a descriptor.
    Buffered,
    /// Reframe retained bytes, then attempt input if active credit remains.
    Read,
}

fn same_packet_type(
    left: &crate::resource::PacketMode,
    right: &crate::resource::PacketMode,
) -> bool {
    left == right
        || matches!((left, right),
        (crate::resource::PacketMode::Named(name), crate::resource::PacketMode::Size(0))
        | (crate::resource::PacketMode::Size(0), crate::resource::PacketMode::Named(name))
        if name == "raw")
}

/// The original raw callback's entry values, not a persistent mode owner.
pub(crate) struct TcpActiveCallback {
    changes_active: bool,
    mode: ActiveMode,
    packet: crate::resource::PacketMode,
}

pub(crate) fn begin_original_tcp_active_callback(
    original: &crate::classic_port::ClassicResource,
    deliveries: &socket_delivery::SocketDeliveryRegistry,
    changes_active: bool,
) -> Result<Option<TcpActiveCallback>, erly_symbols::Atom> {
    let crate::classic_port::ClassicResource::Connected(socket) = original else {
        return Ok(None);
    };
    socket
        .with_value(|state| {
            let inner = state.inner();
            let role = inner.role.lock().expect("TCP role mutex poisoned");
            if changes_active && *role == crate::resource::TcpRole::Connected {
                inner
                    .socket_fd
                    .prepare_read_interest()
                    .map_err(|error| classic_error_atom(&error))?;
            }
            Ok(Some(TcpActiveCallback {
                changes_active,
                mode: state.active_mode_with(|id| deliveries.active_mode(id)),
                packet: inner.with_soft_opts(|opts| opts.packet.clone()),
            }))
        })
        .map_err(|_| atom_einval())?
}

pub(crate) fn finish_original_tcp_active_callback(
    original: &crate::classic_port::ClassicResource,
    resource: &dreamvm_term::ResourceRef,
    deliveries: &socket_delivery::SocketDeliveryRegistry,
    before: Option<&TcpActiveCallback>,
) -> Result<Option<ClassicTcpSetoptsInput>, erly_symbols::Atom> {
    let (crate::classic_port::ClassicResource::Connected(socket), Some(before)) =
        (original, before)
    else {
        return Ok(None);
    };
    let (mode, connected, same_packet) = socket
        .with_value(|state| {
            let inner = state.inner();
            (
                state.active_mode_with(|id| deliveries.active_mode(id)),
                *inner.role.lock().expect("TCP role mutex poisoned")
                    == crate::resource::TcpRole::Connected,
                same_packet_type(
                    &before.packet,
                    &inner.with_soft_opts(|opts| opts.packet.clone()),
                ),
            )
        })
        .map_err(|_| atom_einval())?;
    if before.changes_active {
        tcp_setopt_active_from_original(
            resource,
            deliveries,
            Some(socket),
            None,
            ParsedActiveOpt::Mode(mode),
            None,
            Some(before),
        )?;
    }
    // inet_set_opts returns the trigger only after the whole wire loop succeeds.
    // inet_ctl executes buffered delivery or tcp_inet_input before replying.
    Ok(if !connected || !mode.is_active() {
        None
    } else if before.mode == ActiveMode::Passive && mode != ActiveMode::True && same_packet {
        Some(ClassicTcpSetoptsInput::Read)
    } else if before.mode == ActiveMode::Passive || !same_packet {
        Some(ClassicTcpSetoptsInput::Buffered)
    } else {
        None
    })
}

pub(crate) fn original_tcp_setopt_active_with_passive(
    original: &crate::classic_port::ClassicResource,
    resource: &dreamvm_term::ResourceRef,
    deliveries: &socket_delivery::SocketDeliveryRegistry,
    update: ParsedActiveOpt,
    passive: Option<&mut Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>>,
) -> Result<(), erly_symbols::Atom> {
    let crate::classic_port::ClassicResource::Connected(socket) = original else {
        return match original {
            crate::classic_port::ClassicResource::Listener(listener) => {
                tcp_setopt_active_from_original(
                    resource,
                    deliveries,
                    None,
                    Some(listener),
                    update,
                    passive,
                    None,
                )
            }
            _ => Err(atom_einval()),
        };
    };
    // inet_set_opts changes fields and numeric passive notices in wire order.
    // Selection and its input trigger occur only after the full loop succeeds.
    //
    // A later option can still reject the callback. inet_drv has by then stored
    // `active` and returns without selecting, and the event that wakes the
    // descriptor next delivers `{tcp, S, Data}` to the owner. The input budget
    // is therefore armed only together with the delivery route that publishes
    // it: a classic connected port registers its route here, selection stays
    // with the final step.
    // Read the port identity outside the socket's own lock: it takes that lock.
    let classic_port = matches!(
        crate::classic_port::socket_identity(resource),
        socket_delivery::SocketIdentity::Port(_)
    );
    let (needs_route, owner) = socket
        .with_value(|state| {
            let connected = *state.inner().role.lock().expect("TCP role mutex poisoned")
                == crate::resource::TcpRole::Connected;
            (
                connected && classic_port && state.delivery_id().is_none(),
                state.owner(),
            )
        })
        .map_err(|_| atom_einval())?;
    let current = socket
        .with_value(|state| state.active_mode_with(|id| deliveries.active_mode(id)))
        .map_err(|_| atom_einval())?;
    let (mode, notify) = transition_active_mode(current, update).map_err(|_| atom_einval())?;
    if let (true, true, Some(owner)) = (needs_route, mode.is_active(), owner.clone()) {
        register_classic_active_delivery(socket, resource, deliveries, owner, mode)?;
    } else {
        socket
            .with_value(|state| {
                if let Some(id) = state.delivery_id() {
                    if let Some(owner) = state.owner()
                        && !deliveries.arm(id, mode, owner, None)
                    {
                        return Err(atom_einval());
                    }
                } else {
                    state.set_unregistered_active(mode);
                }
                state.inner().arm_budget(mode);
                Ok(())
            })
            .map_err(|_| atom_einval())??;
    }
    if notify && let Some(notice) = passive.and_then(Option::take) {
        notice.commit();
    }
    Ok(())
}

/// Register the classic delivery route for an active mode and arm the input
/// budget with it, as one step. Selection of the descriptor is not touched.
fn register_classic_active_delivery(
    socket: &Resource<SocketState>,
    resource: &dreamvm_term::ResourceRef,
    deliveries: &socket_delivery::SocketDeliveryRegistry,
    owner: dreamvm_term::Pid,
    mode: ActiveMode,
) -> Result<(), erly_symbols::Atom> {
    let identity = crate::classic_port::socket_identity(resource);
    let delivery = deliveries
        .register(owner.clone(), identity, SocketKind::Tcp)
        .ok_or(atom_einval())?;
    let (tx, rx) = std::sync::mpsc::channel();
    if !deliveries.arm(delivery, mode, owner, Some(rx)) {
        deliveries.deregister(delivery);
        return Err(atom_einval());
    }
    socket
        .with_value(|state| {
            state.set_classic_delivery(
                delivery,
                crate::resource::ClassicActiveDelivery {
                    sender: tx,
                    waker: deliveries.waker_for_registration(delivery),
                },
            );
            state.inner().arm_budget(mode);
        })
        .map_err(|_| {
            deliveries.deregister(delivery);
            atom_einval()
        })
}

pub(crate) fn original_tcp_setopt_apply(
    original: &crate::classic_port::ClassicResource,
    resource: &dreamvm_term::ResourceRef,
    deliveries: &socket_delivery::SocketDeliveryRegistry,
    option: &SelectedInetSetOpt,
) -> Result<(), erly_symbols::Atom> {
    match original {
        crate::classic_port::ClassicResource::Connected(socket) => {
            tcp_setopt_from_original(resource, deliveries, Some(socket), None, option)
        }
        crate::classic_port::ClassicResource::Listener(listener) => {
            tcp_setopt_from_original(resource, deliveries, None, Some(listener), option)
        }
        crate::classic_port::ClassicResource::Datagram(_) => Err(atom_einval()),
    }
}

fn tcp_setopt_active_from_original(
    resource: &dreamvm_term::ResourceRef,
    deliveries: &socket_delivery::SocketDeliveryRegistry,
    socket: Option<&Resource<SocketState>>,
    listener: Option<&Resource<ListenerState>>,
    update: ParsedActiveOpt,
    mut passive: Option<&mut Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>>,
    before: Option<&TcpActiveCallback>,
) -> Result<(), erly_symbols::Atom> {
    if let Some(socket) = socket {
        let inner = socket
            .with_value(|state| state.clone_inner())
            .map_err(|_| atom_einval())?;
        // Decide, register and arm as one step: the mode this call extends
        // and the registration it creates are the ones a concurrent call sees.
        let serial = Arc::clone(&inner.active_transition);
        let _serial = serial
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (owner, delivery, current) = socket
            .with_value(|state| {
                (
                    state.owner(),
                    state.delivery_id(),
                    state.active_mode_with(|id| deliveries.active_mode(id)),
                )
            })
            .map_err(|_| atom_einval())?;
        let (mode, notify_passive) =
            transition_active_mode(current, update).map_err(|_| atom_einval())?;
        let connected = *inner.role.lock().expect("TCP role mutex poisoned")
            == crate::resource::TcpRole::Connected;
        // inet_set_opts retains intent in every role, but selects TCP input
        // only on an active-mode change in CONNECTED. FDOPEN alone must not
        // turn a listener's stored active=true into a fresh read selection.
        // OTP compares the driver's active kind, not its multi packet count.
        // Extending an existing Multi budget does not select a replacement fd.
        let old_mode = before.map_or(current, |before| before.mode);
        let selection_changed = std::mem::discriminant(&mode) != std::mem::discriminant(&old_mode);
        let same_packet = before.is_none_or(|before| {
            let packet = inner.with_soft_opts(|opts| opts.packet.clone());
            same_packet_type(&before.packet, &packet)
        });
        let admit_reader = connected && mode.is_active() && selection_changed;
        if before.is_none() && connected && selection_changed {
            inner
                .socket_fd
                .prepare_read_interest()
                .map_err(|error| classic_error_atom(&error))?;
        }
        if delivery.is_none() && (!admit_reader || owner.is_none()) {
            socket
                .with_value(|state| state.set_unregistered_active(mode))
                .map_err(|_| atom_einval())?;
        }
        if let Some(owner) = owner {
            let mut reader = None;
            if let Some(delivery) = delivery {
                if !deliveries.arm(delivery, mode, owner.clone(), None) {
                    return Err(atom_einval());
                }
                inner.arm_budget(mode);
            } else if admit_reader {
                let handle =
                    tokio::runtime::Handle::try_current().map_err(|_| atom_no_runtime())?;
                let identity = crate::classic_port::socket_identity(resource);
                let classic = matches!(&identity, socket_delivery::SocketIdentity::Port(_));
                let delivery = deliveries
                    .register(owner.clone(), identity, SocketKind::Tcp)
                    .ok_or(atom_einval())?;
                let (tx, rx) = std::sync::mpsc::channel();
                if !deliveries.arm(delivery, mode, owner.clone(), Some(rx)) {
                    deliveries.deregister(delivery);
                    return Err(atom_einval());
                }
                inner.arm_budget(mode);
                if classic {
                    socket
                        .with_value(|state| {
                            state.set_classic_delivery(
                                delivery,
                                crate::resource::ClassicActiveDelivery {
                                    sender: tx,
                                    waker: deliveries.waker_for_registration(delivery),
                                },
                            )
                        })
                        .map_err(|_| {
                            deliveries.deregister(delivery);
                            atom_einval()
                        })?;
                } else {
                    socket
                        .with_value(|state| state.set_delivery_id(delivery))
                        .map_err(|_| {
                            deliveries.deregister(delivery);
                            atom_einval()
                        })?;
                    reader = Some((tx, handle, delivery));
                }
            }
            if connected && selection_changed {
                let wake = {
                    let role = inner.role.lock().expect("TCP role mutex poisoned");
                    (*role == crate::resource::TcpRole::Connected)
                        .then(|| {
                            inner.socket_fd.set_read_interest(
                                mode.is_active(),
                                old_mode == ActiveMode::Passive
                                    && mode != ActiveMode::True
                                    && same_packet,
                            )
                        })
                        .flatten()
                };
                if let Some(wake) = wake {
                    wake.wake();
                }
            }
            if let Some((tx, handle, delivery)) = reader {
                spawn_socket_reader(
                    inner.clone(),
                    tx,
                    deliveries.waker_for_registration(delivery),
                    &handle,
                );
            }
            if notify_passive {
                if let Some(slot) = passive.as_mut() {
                    if let Some(notice) = slot.take() {
                        notice.commit();
                    }
                } else {
                    deliveries.notify_passive(
                        owner,
                        crate::classic_port::socket_identity(resource),
                        SocketKind::Tcp,
                    );
                }
            }
        }
        return Ok(());
    }
    let listener = listener.ok_or(atom_einval())?;
    let (current, owner) = listener
        .with_value(|state| (state.listen_active(), state.owner()))
        .map_err(|_| atom_einval())?;
    let (mode, notify_passive) =
        transition_active_mode(current, update).map_err(|_| atom_einval())?;
    listener
        .with_value(|state| state.set_listen_active(mode))
        .map_err(|_| atom_einval())?;
    if notify_passive && let Some(owner) = owner {
        if let Some(slot) = passive.as_mut() {
            if let Some(notice) = slot.take() {
                notice.commit();
            }
        } else {
            deliveries.notify_passive(
                owner,
                crate::classic_port::socket_identity(resource),
                SocketKind::Tcp,
            );
        }
    }
    Ok(())
}

fn tcp_setopt_from_original(
    resource: &dreamvm_term::ResourceRef,
    deliveries: &socket_delivery::SocketDeliveryRegistry,
    socket: Option<&Resource<SocketState>>,
    listener: Option<&Resource<ListenerState>>,
    option: &SelectedInetSetOpt,
) -> Result<(), erly_symbols::Atom> {
    match option {
        SelectedInetSetOpt::Sctp(_) | SelectedInetSetOpt::Udp(_) => return Err(atom_einval()),
        SelectedInetSetOpt::Kernel(kernel, soft) => {
            if let Some(socket) = socket {
                let fd = socket
                    .with_value(|state| {
                        if let ConnectKernelOpt::Linger(on, seconds) = kernel {
                            state
                                .inner()
                                .tcp_callback
                                .set_linger_zero(*on && *seconds == 0);
                        }
                        state.inner().socket_fd.clone()
                    })
                    .map_err(|_| atom_einval())?;
                let applied = fd.apply_option(kernel);
                if applied.is_err() && kernel.propagates_setopt_error() {
                    return Err(atom_einval());
                }
                if let Some(soft) = soft {
                    socket
                        .with_value(|state| {
                            state.update_soft_opts(|opts| apply_soft_opt(opts, soft))
                        })
                        .map_err(|_| atom_einval())?;
                }
            } else {
                let listener = listener.ok_or(atom_einval())?;
                let cell = listener
                    .with_value(|state| state.clone_inner())
                    .map_err(|_| atom_einval())?;
                let fd = cell.kind().ok_or(atom_einval())?;
                let applied = fd.apply_option(kernel);
                if applied.is_err() && kernel.propagates_setopt_error() {
                    return Err(atom_einval());
                }
                if let Some(soft) = soft {
                    listener
                        .with_value(|state| {
                            state.update_soft_opts(|opts| apply_soft_opt(opts, soft))
                        })
                        .map_err(|_| atom_einval())?;
                }
            }
        }
        SelectedInetSetOpt::Action(action) => match action {
            SetoptsEntry::Active(update) => tcp_setopt_active_from_original(
                resource, deliveries, socket, listener, *update, None, None,
            )?,
            SetoptsEntry::Soft(soft) => {
                if let Some(socket) = socket {
                    socket
                        .with_value(|state| {
                            state.update_soft_opts(|opts| apply_soft_opt(opts, soft))
                        })
                        .map_err(|_| atom_einval())?;
                } else {
                    listener
                        .ok_or(atom_einval())?
                        .with_value(|state| {
                            state.update_soft_opts(|opts| apply_soft_opt(opts, soft))
                        })
                        .map_err(|_| atom_einval())?;
                }
            }
            SetoptsEntry::SendTimeout(timeout) => {
                if let Some(socket) = socket {
                    socket
                        .with_value(|state| {
                            state.set_send_timeout_ms(*timeout);
                            state.update_soft_opts(|opts| opts.send_timeout_ms = *timeout);
                        })
                        .map_err(|_| atom_einval())?;
                } else {
                    listener
                        .ok_or(atom_einval())?
                        .with_value(|state| {
                            state.update_soft_opts(|opts| opts.send_timeout_ms = *timeout)
                        })
                        .map_err(|_| atom_einval())?;
                }
            }
            SetoptsEntry::SendTimeoutClose(close) => {
                if let Some(socket) = socket {
                    socket
                        .with_value(|state| {
                            state.set_send_timeout_close(*close);
                            state.update_soft_opts(|opts| opts.send_timeout_close = *close);
                        })
                        .map_err(|_| atom_einval())?;
                } else {
                    listener
                        .ok_or(atom_einval())?
                        .with_value(|state| {
                            state.update_soft_opts(|opts| opts.send_timeout_close = *close)
                        })
                        .map_err(|_| atom_einval())?;
                }
            }
            SetoptsEntry::ExitOnClose(exit) => {
                if let Some(socket) = socket {
                    socket
                        .with_value(|state| {
                            state.set_exit_on_close(*exit);
                            state.update_soft_opts(|opts| opts.exit_on_close = *exit);
                        })
                        .map_err(|_| atom_einval())?;
                } else {
                    listener
                        .ok_or(atom_einval())?
                        .with_value(|state| {
                            state.update_soft_opts(|opts| opts.exit_on_close = *exit)
                        })
                        .map_err(|_| atom_einval())?;
                }
            }
            SetoptsEntry::Other => {}
        },
    }
    Ok(())
}

#[dreamvm_bif_macro::bif(module = "inet", name = "setopts", arity = 2, cost = 5)]
pub fn bif_setopts_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, selected_tcp_socket_input) {
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::Live {
            resource,
            identity: _identity,
        }))) => resource,
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::UnresolvedPort(_)))) => {
            return dreamvm_bif_traits::NativeOutcome::NotHandled;
        }
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::ClosedPort(_port)))) => {
            return selected_tcp_error(call, args, atom_einval());
        }
        Ok(Ok(None)) => return selected_tcp_raise(call, ExceptionSpec::FunctionClause),
        Ok(Err(error)) => return selected_tcp_raise(call, error),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let tcp = lookup_socket(&resource).is_some() || lookup_listener(&resource).is_some();
    let udp = !tcp && crate::udp::is_live_udp_socket(&resource);
    if !tcp && !udp {
        return selected_tcp_error(call, args, atom_einval());
    }
    let is_sctp = udp && crate::sctp::is_live_sctp_socket(&resource);
    let options = match args.with_term_ref(1, |value| selected_inet_setopts_list(value, is_sctp)) {
        Ok(Ok(options)) => options,
        Ok(Err(ExceptionSpec::ExitBadarg)) => return selected_tcp_error(call, args, atom_einval()),
        Ok(Err(error)) => return selected_tcp_raise(call, error),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let callback = lookup_socket(&resource).and_then(|socket| {
        socket
            .with_value(|state| Arc::clone(&state.inner().option_callback))
            .ok()
    });
    let _callback = callback.as_ref().map(|callback| {
        callback
            .lock()
            .expect("socket option callback mutex poisoned")
    });
    // prim_inet encodes the complete list before touching the driver. Its
    // reversed buffer makes the first source entry the final applied value.
    for option in options.iter().rev() {
        let applied = if udp {
            crate::udp::apply_selected_udp_setopt(&resource, option)
        } else {
            selected_tcp_setopt_apply(&resource, option)
        };
        if let Err(reason) = applied {
            return selected_tcp_error(call, args, reason);
        }
    }
    call.return_atom(args, atom_ok())
        .unwrap_or_else(|failure| selected_tcp_raise(call, selected_tcp_install_exception(failure)))
}

/// The parsed active option value for `setopts`.
#[derive(Clone, Copy)]
pub(crate) enum ParsedActiveOpt {
    /// Direct mode switch from a non-integer value: `false` | `true` | `once`.
    /// (Integer `{active, N}` is always [`Self::Delta`] -- OTP accumulates it.)
    Mode(ActiveMode),
    /// Delta accumulation: a signed integer `N` in `[-32768, 32767]` added onto
    /// the current count (OTP `inet_drv.c:6959` `active_count += nval`).
    Delta(i16),
}

/// Apply one classic inet active option to the current mode.
///
/// Integer values are signed deltas only when the current mode is `Multi`;
/// `false`, `true`, and `once` reset the driver's count to zero. A numeric
/// update that lands at zero requests an immediate passive notification.
/// Aggregate overflow is `einval`, even though each encoded delta fits `i16`.
pub(crate) fn transition_active_mode(
    current: ActiveMode,
    update: ParsedActiveOpt,
) -> Result<(ActiveMode, bool), ()> {
    match update {
        ParsedActiveOpt::Mode(mode) => Ok((mode, false)),
        ParsedActiveOpt::Delta(delta) => {
            let count = match current {
                ActiveMode::Multi(n) => i32::try_from(n).map_err(|_| ())?,
                ActiveMode::Passive
                | ActiveMode::Once
                | ActiveMode::True
                | ActiveMode::DriverWord(_) => 0,
            };
            let next = count + i32::from(delta);
            if !(i32::from(i16::MIN)..=i32::from(i16::MAX)).contains(&next) {
                return Err(());
            }
            if next <= 0 {
                Ok((ActiveMode::Passive, true))
            } else {
                Ok((ActiveMode::Multi(next as u32), false))
            }
        }
    }
}

/// The outcome of parsing one `setopts` list entry.
pub(crate) enum SetoptsEntry {
    /// `{active, _}` parsed to a recognised value.
    Active(ParsedActiveOpt),
    /// `{send_timeout, N | infinity}` -- `None` means infinity (no timeout).
    SendTimeout(Option<u64>),
    /// `{send_timeout_close, Bool}`.
    SendTimeoutClose(i32),
    /// `{exit_on_close, Bool}` -- half-close policy.
    ///
    /// `true` (default): EOF on the read side closes the full socket.
    /// `false`: EOF shuts down only the read half; write half stays open.
    ///
    /// OTP: `INET_LOPT_EXITONCLOSE` in
    /// `erts/emulator/drivers/common/inet_drv.c:7009`.
    ExitOnClose(i32),
    /// An inet-driver userspace option (`mode`, `packet`, `buffer`,
    /// `delay_send`, `packet_size`, and related framing controls). DREAM stores
    /// every value for `getopts` and applies the modeled receive behavior from
    /// the same state.
    Soft(SoftOptSet),
    /// A recognised-by-OTP but DREAM-unmodelled option entry: accepted (either
    /// kernel-applied in `inet_apply_kernel_opt` or accepted-and-ignored).
    Other,
}

/// A parsed mutation to a socket's soft inet-driver options.
///
/// Each variant carries the new value for one `INET_LOPT_*` field. Applied to
/// the `SoftOpts` store; round-tripped by `getopts`. See [`crate::resource::SoftOpts`]
/// for the per-field OTP citations and modeled behavior.
pub(crate) enum SoftOptSet {
    NetNamespace(std::sync::Arc<[u8]>),
    /// `{mode, binary|list}` / bare `binary` / bare `list`. `true` == binary.
    BinaryMode(bool),
    DriverMode(i32),
    /// `{packet, _}` framing mode.
    Packet(PacketMode),
    /// `{buffer, N}` -- explicit user set (pins `buffer`, sets `buffer_explicit`).
    Buffer(u32),
    /// `{recbuf, N}` -- mirrored into `SoftOpts` so an unset `buffer` tracks it
    /// (`inet_drv.c:7325`). The kernel `SO_RCVBUF` write is applied separately in
    /// `inet_apply_kernel_opt`; this variant only carries the buffer-tracking.
    RecbufHint(u32),
    /// `{priority, N}` -- `SO_PRIORITY`, applied to the live descriptor.
    Priority(i32),
    /// `{delay_send, Bool}`.
    DelaySend(bool),
    /// `{packet_size, N}`.
    PacketSize(u32),
    /// `{header, N}` -- binary-mode leading-list size.
    Header(u32),
    /// `{deliver, port | term}` -- `true` == term.
    Deliver(bool),
    DriverDeliver(i32),
    /// `{high_watermark, N}`.
    HighWatermark(u32),
    /// `{low_watermark, N}`.
    LowWatermark(u32),
    /// `{line_delimiter, Byte}` -- the byte that terminates a `{packet, line}`
    /// frame. Default `\n` (0x0a), changed by `setopts({line_delimiter, C})`.
    ///
    /// OTP: `INET_LOPT_LINE_DELIM` (`inet_drv.c`);
    /// `prim_inet:type_opt_1(line_delimiter) -> byte` (`prim_inet.erl:1776`).
    LineDelimiter(u8),
    /// `{high_msgq_watermark, N}`.
    HighMsgqWatermark(usize),
    /// `{low_msgq_watermark, N}`.
    LowMsgqWatermark(usize),
    /// `{read_packets, N}`.
    ReadPackets(u32),
    /// `{show_econnreset, Bool}`.
    ShowEconnreset(bool),
    /// `{read_ahead, Bool}`.
    ReadAhead(bool),
    /// `{user_timeout, N}`.
    UserTimeout(u32),
    /// `{debug, Bool}`.
    Debug(bool),
    /// `{nopush, Bool}`.
    Nopush(bool),
}

/// Apply one parsed [`SoftOptSet`] mutation to a [`SoftOpts`] store.
///
/// Shared by `inet:setopts` and the `gen_tcp:listen` open-option builder so the
/// `buffer` auto-tracking (`{recbuf, N}` bumping an unset `buffer`) and the
/// `buffer_explicit` pin behave identically on both paths -- matching the inet
/// driver, where the same `inet_set_opts` code runs at open and at setopts.
pub(crate) fn apply_soft_opt(so: &mut crate::resource::SoftOpts, set: &SoftOptSet) {
    match set {
        SoftOptSet::NetNamespace(value) => so.namespace = Some(std::sync::Arc::clone(value)),
        SoftOptSet::DriverMode(word) => so.binary_mode = *word,
        SoftOptSet::DriverDeliver(word) => so.deliver_term = *word,
        SoftOptSet::BinaryMode(b) => so.binary_mode = i32::from(*b),
        SoftOptSet::Packet(p) => so.packet = p.clone(),
        // Explicit `{buffer, N}` pins the value and sets the
        // `INET_FLG_BUFFER_SET` mirror (`inet_drv.c:8100`). The driver clamps to
        // `INET_BUFFER_MIN` (1).
        SoftOptSet::Buffer(n) => {
            so.buffer = (*n).max(1);
            so.buffer_explicit = true;
        }
        // `{recbuf, N}`: when `buffer` was not explicitly set and `N > buffer`,
        // the driver bumps `buffer` to `N` (`inet_drv.c:7325`). The kernel
        // `SO_RCVBUF` write happens separately in `inet_apply_kernel_opt`.
        SoftOptSet::RecbufHint(n) => {
            if !so.buffer_explicit && *n > so.buffer {
                so.buffer = *n;
            }
        }
        SoftOptSet::Priority(n) => {
            so.priority = *n;
            so.priority_explicit = true;
        }
        SoftOptSet::DelaySend(b) => so.delay_send = *b,
        SoftOptSet::PacketSize(n) => so.packet_size = *n,
        SoftOptSet::Header(n) => so.header = *n,
        SoftOptSet::Deliver(b) => so.deliver_term = i32::from(*b),
        SoftOptSet::HighWatermark(n) => {
            so.low_watermark = so.low_watermark.min(*n);
            so.high_watermark = *n;
        }
        SoftOptSet::LowWatermark(n) => {
            so.high_watermark = so.high_watermark.max(*n);
            so.low_watermark = *n;
        }
        SoftOptSet::LineDelimiter(b) => so.line_delimiter = *b,
        SoftOptSet::HighMsgqWatermark(n) => {
            so.low_msgq_watermark = so.low_msgq_watermark.min(*n);
            so.high_msgq_watermark = *n;
        }
        SoftOptSet::LowMsgqWatermark(n) => {
            so.high_msgq_watermark = so.high_msgq_watermark.max(*n);
            so.low_msgq_watermark = *n;
        }
        SoftOptSet::ReadPackets(n) => so.read_packets = *n,
        SoftOptSet::ShowEconnreset(b) => so.show_econnreset = *b,
        SoftOptSet::ReadAhead(b) => so.read_ahead = *b,
        SoftOptSet::UserTimeout(n) => so.user_timeout = *n,
        SoftOptSet::Debug(b) => so.debug = *b,
        SoftOptSet::Nopush(b) => so.nopush = *b,
    }
}

// ---------------------------------------------------------------------------
// inet:peername/1
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum SelectedTcpEndpointQuery {
    Peer,
    Local,
}

#[derive(Clone, Copy)]
enum SelectedTcpEndpointShape {
    One,
    List,
    Port,
}

fn selected_tcp_endpoint_value<'build>(
    builder: &mut NativeBuild<'_, 'build>,
    endpoint: Endpoint,
    shape: SelectedTcpEndpointShape,
) -> Result<NativeBuilt<'build>, dreamvm_term::RegionSetTermBuildRejection> {
    let value = match (shape, endpoint) {
        (SelectedTcpEndpointShape::Port, Endpoint::Inet(address)) => {
            builder.small(i64::from(address.port()))?
        }
        (SelectedTcpEndpointShape::Port, Endpoint::Unix(path)) => builder.binary(path)?,
        (shape, Endpoint::Inet(address)) => {
            let ip = crate::selected_build::ip(builder, address.ip())?;
            let port = builder.small(i64::from(address.port()))?;
            let endpoint = builder.tuple(&[ip, port])?;
            if matches!(shape, SelectedTcpEndpointShape::List) {
                let nil = builder.nil()?;
                builder.cons(endpoint, nil)?
            } else {
                endpoint
            }
        }
        (shape, Endpoint::Unix(path)) => {
            let local = builder.atom(crate::atoms::atom_local())?;
            let path = builder.binary(path)?;
            let endpoint = builder.tuple(&[local, path])?;
            if matches!(shape, SelectedTcpEndpointShape::List) {
                let nil = builder.nil()?;
                builder.cons(endpoint, nil)?
            } else {
                endpoint
            }
        }
    };
    Ok(value)
}

fn selected_tcp_endpoint<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    query: SelectedTcpEndpointQuery,
    shape: SelectedTcpEndpointShape,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, selected_tcp_socket_input) {
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::Live {
            resource,
            identity: _identity,
        }))) => resource,
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::UnresolvedPort(_)))) => {
            return dreamvm_bif_traits::NativeOutcome::NotHandled;
        }
        Ok(Ok(Some(crate::classic_port::SelectedSocketInput::ClosedPort(_port)))) => {
            return selected_tcp_error(call, args, atom_einval());
        }
        Ok(Ok(None)) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
        Ok(Err(reason)) => return selected_tcp_raise(call, reason),
        Err(_) => return selected_tcp_raise(call, ExceptionSpec::RustPanic),
    };
    let endpoint = match query {
        SelectedTcpEndpointQuery::Peer => {
            if let Some(socket) = lookup_socket(&resource) {
                let inner = match socket.with_value(|state| state.clone_inner()) {
                    Ok(inner) => inner,
                    Err(_) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
                };
                match socket_peer_addr(&inner) {
                    Some(endpoint) => endpoint,
                    None => return selected_tcp_error(call, args, atom_closed()),
                }
            } else if let Some(endpoint) = crate::udp::try_udp_peer_addr(&resource) {
                endpoint
            } else if lookup_listener(&resource).is_some()
                || crate::udp::is_live_udp_socket(&resource)
            {
                return selected_tcp_error(call, args, atom_enotconn());
            } else if is_closed_handle(&resource) {
                return selected_tcp_error(call, args, atom_einval());
            } else {
                return selected_tcp_raise(call, ExceptionSpec::Badarg);
            }
        }
        SelectedTcpEndpointQuery::Local => {
            if let Some(socket) = lookup_socket(&resource) {
                let inner = match socket.with_value(|state| state.clone_inner()) {
                    Ok(inner) => inner,
                    Err(_) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
                };
                match socket_local_addr(&inner) {
                    Some(endpoint) => endpoint,
                    None => return selected_tcp_error(call, args, atom_closed()),
                }
            } else if let Some(listener) = lookup_listener(&resource) {
                match listener.with_value(|state| state.local_addr()) {
                    Ok(endpoint) => endpoint,
                    Err(_) => return selected_tcp_raise(call, ExceptionSpec::Badarg),
                }
            } else if let Some(endpoint) = crate::udp::try_udp_local_addr(&resource) {
                endpoint
            } else if is_closed_handle(&resource) {
                return selected_tcp_error(call, args, atom_einval());
            } else {
                return selected_tcp_raise(call, ExceptionSpec::Badarg);
            }
        }
    };
    call.return_built(args, &[], move |builder| {
        let endpoint = selected_tcp_endpoint_value(builder, endpoint, shape)?;
        let ok = builder.atom(atom_ok())?;
        let result = builder.tuple(&[ok, endpoint])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_tcp_raise(call, selected_tcp_install_exception(failure)))
}

#[dreamvm_bif_macro::bif(module = "inet", name = "peername", arity = 1, cost = 3)]
pub fn bif_peername_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_tcp_endpoint(
        call,
        args,
        SelectedTcpEndpointQuery::Peer,
        SelectedTcpEndpointShape::One,
    )
}

#[dreamvm_bif_macro::bif(module = "inet", name = "sockname", arity = 1, cost = 3)]
pub fn bif_sockname_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_tcp_endpoint(
        call,
        args,
        SelectedTcpEndpointQuery::Local,
        SelectedTcpEndpointShape::One,
    )
}

#[dreamvm_bif_macro::bif(module = "inet", name = "peernames", arity = 1, cost = 3)]
pub fn bif_peernames_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_tcp_endpoint(
        call,
        args,
        SelectedTcpEndpointQuery::Peer,
        SelectedTcpEndpointShape::List,
    )
}

#[dreamvm_bif_macro::bif(module = "inet", name = "socknames", arity = 1, cost = 3)]
pub fn bif_socknames_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_tcp_endpoint(
        call,
        args,
        SelectedTcpEndpointQuery::Local,
        SelectedTcpEndpointShape::List,
    )
}

#[dreamvm_bif_macro::bif(module = "inet", name = "port", arity = 1, cost = 2)]
pub fn bif_port_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_tcp_endpoint(
        call,
        args,
        SelectedTcpEndpointQuery::Local,
        SelectedTcpEndpointShape::Port,
    )
}

// ---------------------------------------------------------------------------
// inet:port/1
// ---------------------------------------------------------------------------

/// Monitor a native Resource socket. Classic Port sockets use the loaded OTP
/// wrapper and canonical Port monitor protocol. The reference is installed before
/// its registry record becomes visible, then the close race is resolved by a
/// liveness recheck against the exact retained socket identity.

#[dreamvm_bif_macro::bif(module = "inet", name = "monitor", arity = 1, cost = 2)]
pub fn bif_inet_monitor_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let resource = match args.with_term_ref(0, |socket| socket.retain_resource()) {
        Ok(Ok(Some(resource))) => resource,
        Ok(Ok(None)) => return selected_tcp_close_raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_tcp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_tcp_close_raise(call, ExceptionSpec::RustPanic),
    };
    if !is_known_socket_resource(&resource) {
        return selected_tcp_close_raise(call, ExceptionSpec::Badarg);
    }

    let Some(registry) = crate::monitor::snapshot_current_monitor_registry() else {
        return selected_tcp_close_raise(call, ExceptionSpec::RustPanic);
    };
    let mref = fresh_socket_monitor_identity(&registry);
    let returned = mref.clone();
    let outcome = match call.return_built(args, &[], move |builder| {
        let reference = builder.reference(returned)?;
        builder.select(reference)
    }) {
        Ok(outcome) => outcome,
        Err(dreamvm_bif_traits::NativeCallInstallRejection::Allocation)
        | Err(dreamvm_bif_traits::NativeCallInstallRejection::Build(
            dreamvm_term::RegionSetTermBuildRejection::Allocation,
        )) => return selected_tcp_close_raise(call, ExceptionSpec::SystemLimit),
        Err(_) => return selected_tcp_close_raise(call, ExceptionSpec::RustPanic),
    };
    if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_))
        && let Some(watcher) = async_bif::owning_pid_attribution()
        && registry.register_owned(
            resource.clone(),
            mref,
            watcher.clone(),
            socket_delivery::waker_for_pid(watcher),
        )
        && !is_live_socket_resource(&resource)
    {
        notify_socket_down_atom(&registry, resource.as_ptr() as usize, "noproc");
    }
    outcome
}

/// Cancel a retained native Resource monitor. Classic Port references use the
/// loaded OTP wrapper. This provider installs its boolean before changing the
/// registry. The owner holds the monitor lock through both steps so close and
/// cancel cannot disagree about whether the reference was live.

#[dreamvm_bif_macro::bif(module = "inet", name = "cancel_monitor", arity = 1, cost = 2)]
pub fn bif_inet_cancel_monitor_1_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let reference = match args.with_term_ref(0, |value| {
        if value.class()? != dreamvm_term::LexicalTermClass::Reference {
            return Ok((false, None));
        }
        value
            .with_ordinary_ref(Clone::clone)
            .map(|reference| (true, reference))
    }) {
        Ok(Ok((true, Some(reference)))) => reference,
        Ok(Ok((true, None))) => {
            return call
                .return_bool(args, false)
                .unwrap_or_else(|_| selected_tcp_close_raise(call, ExceptionSpec::SystemLimit));
        }
        Ok(Ok((false, _))) => return selected_tcp_close_raise(call, ExceptionSpec::Badarg),
        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation))
        | Err(dreamvm_bif_traits::BifArgAccessRejection::Projection(
            dreamvm_term::RegionSetTermProjectionRejection::Allocation,
        )) => return selected_tcp_close_raise(call, ExceptionSpec::SystemLimit),
        Ok(Err(_)) | Err(_) => return selected_tcp_close_raise(call, ExceptionSpec::RustPanic),
    };
    let watcher = async_bif::owning_pid_attribution();
    let Some(registry) = crate::monitor::snapshot_current_monitor_registry() else {
        return selected_tcp_close_raise(call, ExceptionSpec::RustPanic);
    };
    let mut terminal = |cancelled| call.return_bool(args, cancelled);
    let result = if let Some(watcher) = watcher {
        registry.cancel_owned_with_terminal(&reference, &watcher, terminal)
    } else {
        terminal(false)
    };
    match result {
        Ok(outcome) => outcome,
        Err(_) => selected_tcp_close_raise(call, ExceptionSpec::SystemLimit),
    }
}

/// Whether a resource ref is one of DREAM's own sockets -- a live TCP socket,
/// listener, or UDP socket, or a once-live handle that has since closed.
fn is_known_socket_resource(rref: &dreamvm_term::ResourceRef) -> bool {
    is_live_socket_resource(rref) || is_closed_handle(rref)
}

fn is_live_socket_resource(rref: &dreamvm_term::ResourceRef) -> bool {
    lookup_socket(rref).is_some()
        || lookup_listener(rref).is_some()
        || crate::udp::is_live_udp_socket(rref)
}

pub(crate) fn notify_retained_socket_down(
    registry: &crate::monitor::InetMonitorRegistry,
    socket_key: usize,
    reason: &dreamvm_term::OwnedTerm,
) {
    registry.socket_down_owned(socket_key, reason);
}

pub(crate) fn notify_socket_down_atom(
    registry: &crate::monitor::InetMonitorRegistry,
    socket_key: usize,
    reason: &'static str,
) {
    registry.socket_down_owned(
        socket_key,
        &dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known(reason)),
    );
}

/// Mint a fresh reference for `inet:monitor/1`.
///
/// Uses the same global ref counter as `erlang:make_ref/0`
/// (`dreamvm_term::next_ref_counter`) so the monitor tag is unique across every
/// ref-minting site. The node is the boot sentinel (`nonode@nohost`): an inet
/// socket monitor is node-local and never crosses the distribution wire, so the
/// sentinel node matches the existing inet-crate convention for locally-minted
/// references.
fn fresh_socket_monitor_identity(
    registry: &crate::monitor::InetMonitorRegistry,
) -> dreamvm_term::Ref {
    let words = dreamvm_term::ref_counter_words(dreamvm_term::next_ref_counter());
    registry
        .identity_domain()
        .mint_ref(words)
        .expect("socket monitor reference words satisfy OTP bounds")
}

#[cfg(test)]
mod receive_length_tests {
    use super::*;
    use crate::resource::{AcceptedStream, PacketMode, SocketState};

    #[tokio::test]
    async fn receive_length_above_otp_packet_bound_is_enomem() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let connect = tokio::net::TcpStream::connect(listener.local_addr().unwrap());
        let (client, accepted) = tokio::join!(connect, listener.accept());
        let _client = client.unwrap();
        let (server, _) = accepted.unwrap();
        let socket = Resource::new_unregistered(
            SocketState::new(
                AcceptedStream::Tcp(server),
                None,
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            )
            .expect("socket state"),
        );
        let at_bound = prepare_classic_tcp_receive(&socket, TCP_MAX_PACKET_SIZE as i32, None);
        assert!(at_bound.is_ok());
        drop(at_bound);
        let over = prepare_classic_tcp_receive(&socket, TCP_MAX_PACKET_SIZE as i32 + 1, None);
        assert_eq!(
            over.err().map(|atom| atom.as_str().to_owned()),
            Some("enomem".to_owned())
        );

        let wrapped_neg = prepare_classic_tcp_receive(&socket, i32::MIN, None);
        assert!(wrapped_neg.is_ok());
        assert_eq!(wrapped_neg.unwrap().length, 0);

        socket
            .with_value(|state| {
                state.update_soft_opts(|so| so.packet = PacketMode::Size(2));
            })
            .unwrap();
        let framed_wrapped = prepare_classic_tcp_receive(&socket, i32::MIN, None);
        assert_eq!(
            framed_wrapped.err().map(|atom| atom.as_str().to_owned()),
            Some("einval".to_owned())
        );
        let framed_zero = prepare_classic_tcp_receive(&socket, 0, None);
        assert!(framed_zero.is_ok());
    }

    #[test]
    fn decode_tcp_recv_length_i32_matches_otp_int32_wrap() {
        let runtime =
            dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).expect("test heap");
        let decode = |heap: &mut dreamvm_gc::ProcessHeap, w| {
            heap.with_term_scope(|mut scope| {
                scope
                    .with_term_ref(w, |r| decode_tcp_recv_length_i32(&r))
                    .unwrap()
            })
        };

        // 0 -> 0
        let w0 = heap.with_term_scope(|scope| scope.small(0).unwrap());
        assert_eq!(decode(&mut heap, w0), Ok(0));

        // 5 -> 5
        let w5 = heap.with_term_scope(|scope| scope.small(5).unwrap());
        assert_eq!(decode(&mut heap, w5), Ok(5));

        // -1 -> Badarg
        let w_neg = heap.with_term_scope(|scope| scope.small(-1).unwrap());
        assert_eq!(decode(&mut heap, w_neg), Err(ExceptionSpec::Badarg));

        // 1 << 31 -> -2147483648
        let w_wrap_neg = heap.with_term_scope(|scope| scope.small(1i64 << 31).unwrap());
        assert_eq!(decode(&mut heap, w_wrap_neg), Ok(i32::MIN));

        // (1 << 32) + 5 -> 5
        let w_wrap_5 = heap.with_term_scope(|scope| scope.small((1i64 << 32) + 5).unwrap());
        assert_eq!(decode(&mut heap, w_wrap_5), Ok(5));

        // (1 << 32) + 0x4000001 -> 0x4000001
        let w_wrap_enomem =
            heap.with_term_scope(|scope| scope.small((1i64 << 32) + 0x4000001).unwrap());
        assert_eq!(decode(&mut heap, w_wrap_enomem), Ok(0x4000001));

        // Bignum: (1 << 64) + 3 -> 3
        let big = num_bigint::BigInt::from(1u128 << 64) + 3u32;
        let plan = dreamvm_term::PreparedTermBuildPlan::build(0, move |builder, _| {
            let term = builder.bigint(big)?;
            builder.select_result(term)
        })
        .expect("plan builds");
        let mut w_big = heap.with_term_scope(|scope| scope.nil());
        heap.with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    plan,
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        0,
                        Box::new([]),
                    )
                    .unwrap(),
                    |atom| {
                        Ok::<_, std::convert::Infallible>(dreamvm_term::atom_registry::intern_atom(
                            &atom,
                        ))
                    },
                    |_| Ok::<_, std::convert::Infallible>(dreamvm_gc::Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts()
                .0
                .publish_into(&mut w_big);
        });
        assert_eq!(decode(&mut heap, w_big), Ok(3));
    }
}

#[cfg(test)]
mod banked_receive_tests {
    use super::*;
    use crate::classic_tcp_input::{ClassicTcpInput, ClassicTcpInputEvent};
    use crate::resource::{AcceptedStream, PacketMode, TcpRole};
    use crate::socket_descriptor::ClassicSocket;
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::time::Duration;

    #[tokio::test]
    async fn banked_receive_frames_original_partial_bytes_and_eof() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let donor = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        let socket = ClassicSocket::new(donor.as_raw_fd(), (1, 1)).unwrap();
        let state = SocketState::new_with_role(
            AcceptedStream::External(socket),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            TcpRole::Connected,
        )
        .unwrap();
        let inner = state.clone_inner();
        {
            let mut opts = inner.soft_opts.lock().unwrap();
            opts.packet = PacketMode::Size(2);
            opts.binary_mode = 1;
        }
        let resource = Resource::new_unregistered(state);
        let mut input =
            ClassicTcpInput::prepare(resource.clone(), tokio::runtime::Handle::current()).unwrap();
        let request =
            prepare_banked_classic_tcp_receive(&resource, &[255, 255, 255, 255, 0, 0, 0, 0])
                .unwrap();
        assert_eq!(request.length(), 0);
        input.admit_receive();
        peer.write_all(&[0, 3, b'a']).unwrap();
        let ClassicTcpInputEvent::Bytes(count) = tokio::time::timeout(
            Duration::from_secs(3),
            std::future::poll_fn(|cx| input.poll_input(cx, None)),
        )
        .await
        .unwrap() else {
            panic!("first physical input");
        };
        assert!(
            std::future::poll_fn(|cx| input.poll_passive_result(
                cx,
                Some(count),
                Some(request.length())
            ))
            .await
            .is_none()
        );
        assert_eq!(&*inner.recv_buf.lock().await, &[0, 3, b'a']);
        peer.write_all(b"bc").unwrap();
        let ClassicTcpInputEvent::Bytes(count) = tokio::time::timeout(
            Duration::from_secs(3),
            std::future::poll_fn(|cx| input.poll_input(cx, None)),
        )
        .await
        .unwrap() else {
            panic!("second physical input");
        };
        let result = std::future::poll_fn(|cx| {
            input.poll_passive_result(cx, Some(count), Some(request.length()))
        })
        .await
        .unwrap();
        assert!(matches!(result.io, RecvIo::Data(Ok(ref data)) if data == b"abc"));
        assert!(inner.recv_buf.lock().await.is_empty());
        input.finish_receive();
        input.admit_receive();
        drop(peer);
        let ClassicTcpInputEvent::Error(error) = tokio::time::timeout(
            Duration::from_secs(3),
            std::future::poll_fn(|cx| input.poll_input(cx, None)),
        )
        .await
        .unwrap() else {
            panic!("EOF must complete original input");
        };
        assert_eq!(classic_error_atom(&error).as_str(), "closed");
    }

    #[tokio::test]
    async fn banked_validation_preserves_role_and_original_selection() {
        let old = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let donor = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        let socket = ClassicSocket::new(old.as_raw_fd(), (1, 1)).unwrap();
        let state = SocketState::new_with_role(
            AcceptedStream::External(socket.clone()),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            TcpRole::Listening,
        )
        .unwrap();
        let inner = state.clone_inner();
        let resource = Resource::new_unregistered(state);
        assert_eq!(
            prepare_banked_classic_tcp_receive(&resource, &[])
                .err()
                .unwrap()
                .as_str(),
            "enotconn"
        );
        let sendfile = SelectedClassicSendfileSocket(SelectedClassicSendfileHandle::Connected(
            resource.clone(),
        ));
        assert_eq!(sendfile.check_transport().unwrap_err().as_str(), "enotconn");
        let mut input =
            ClassicTcpInput::prepare(resource.clone(), tokio::runtime::Handle::current()).unwrap();
        input.admit_accept().unwrap();
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(
                input.poll_input(cx, None).is_pending()
            ))
            .await
        );
        {
            let mut role = inner.role.lock().unwrap();
            socket.replace(donor.as_raw_fd(), (1, 1)).unwrap();
            *role = TcpRole::Connected;
        }
        assert_eq!(
            prepare_banked_classic_tcp_receive(&resource, &[])
                .err()
                .unwrap()
                .as_str(),
            "einval"
        );
        let _request =
            prepare_banked_classic_tcp_receive(&resource, &[255, 255, 255, 255, 0, 0, 0, 0])
                .unwrap();
        peer.write_all(b"current").unwrap();
        assert!(
            tokio::time::timeout(
                Duration::from_millis(100),
                std::future::poll_fn(|cx| input.poll_input(cx, None))
            )
            .await
            .is_err()
        );
        let _ready = std::net::TcpStream::connect(old.local_addr().unwrap()).unwrap();
        let ClassicTcpInputEvent::Bytes(count) = tokio::time::timeout(
            Duration::from_secs(3),
            std::future::poll_fn(|cx| input.poll_input(cx, None)),
        )
        .await
        .unwrap() else {
            panic!("original selected event reads current descriptor");
        };
        assert_eq!(input.bytes(count), b"current");
    }
    #[tokio::test]
    async fn pending_active_publication_returns_buffer_after_passive_change() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let donor = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        let socket = ClassicSocket::new(donor.as_raw_fd(), (1, 1)).unwrap();
        let state = SocketState::new_with_role(
            AcceptedStream::External(socket),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            TcpRole::Connected,
        )
        .unwrap();
        let inner = state.clone_inner();
        let registry =
            socket_delivery::SocketDeliveryRegistry::new(dreamvm_term::VmIdentityDomain::new());
        let (sender, receiver) = std::sync::mpsc::channel();
        state.set_classic_delivery(
            0,
            crate::resource::ClassicActiveDelivery {
                sender,
                waker: registry.waker(),
            },
        );
        let resource = Resource::new_unregistered(state);
        let mut input =
            ClassicTcpInput::prepare(resource, tokio::runtime::Handle::current()).unwrap();
        input.admit_receive();
        peer.write_all(b"held active bytes").unwrap();
        let ClassicTcpInputEvent::Bytes(count) = tokio::time::timeout(
            Duration::from_secs(3),
            std::future::poll_fn(|cx| input.poll_input(cx, None)),
        )
        .await
        .unwrap() else {
            panic!("original physical read");
        };
        let held = inner.recv_buf.clone().lock_owned().await;
        inner.arm_budget(ActiveMode::True);
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(
                input.poll_retained_bytes(cx, count).is_pending(),
            ))
            .await
        );
        assert!(input.active_publication_pending());
        inner.arm_budget(ActiveMode::Passive);
        drop(held);
        assert!(matches!(
            std::future::poll_fn(|cx| { input.poll_retained_bytes(cx, count) }).await,
            ClassicTcpInputEvent::Active { alive: true }
        ));
        assert!(!input.active_publication_pending());
        assert!(receiver.try_recv().is_err());
        assert_eq!(&*inner.recv_buf.lock().await, b"held active bytes");
        let result = std::future::poll_fn(|cx| input.poll_passive_result(cx, None, Some(0)))
            .await
            .unwrap();
        assert!(matches!(result.io, RecvIo::Data(Ok(ref data)) if data == b"held active bytes"));
        assert!(inner.recv_buf.lock().await.is_empty());
    }

    #[tokio::test]
    async fn buffered_passive_completion_rechecks_current_role_and_mode() {
        use dreamvm_resources::socket_delivery::ActiveMode;
        for change_mode in [true, false] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let donor = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let (mut peer, _) = listener.accept().unwrap();
            let socket = ClassicSocket::new(donor.as_raw_fd(), (1, 1)).unwrap();
            let state = SocketState::new_with_role(
                AcceptedStream::External(socket),
                None,
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
                TcpRole::Connected,
            )
            .unwrap();
            let inner = state.clone_inner();
            let resource = Resource::new_unregistered(state);
            let mut input =
                ClassicTcpInput::prepare(resource.clone(), tokio::runtime::Handle::current())
                    .unwrap();
            input.admit_receive();
            peer.write_all(b"retained").unwrap();
            let ClassicTcpInputEvent::Bytes(count) = tokio::time::timeout(
                Duration::from_secs(3),
                std::future::poll_fn(|cx| input.poll_input(cx, None)),
            )
            .await
            .unwrap() else {
                panic!("physical passive input");
            };
            let original = input.bytes(count).to_vec();
            let held = inner.recv_buf.clone().lock_owned().await;
            assert!(
                std::future::poll_fn(|cx| std::task::Poll::Ready(
                    input
                        .poll_passive_result(cx, Some(count), Some(0))
                        .is_pending()
                ))
                .await
            );
            if change_mode {
                resource
                    .with_value(|state| state.set_unregistered_active(ActiveMode::True))
                    .unwrap();
                inner.arm_budget(ActiveMode::True);
            } else {
                *inner.role.lock().unwrap() = TcpRole::Open;
            }
            drop(held);
            let result =
                std::future::poll_fn(|cx| input.poll_passive_result(cx, Some(count), Some(0)))
                    .await;
            assert!(
                result.is_none(),
                "current role/mode must still admit passive token completion"
            );
            assert_eq!(&*inner.recv_buf.lock().await, &original);
        }
    }
}
