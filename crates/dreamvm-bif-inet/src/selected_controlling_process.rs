//! Selected provider authority for classic inet ownership transfer.

use std::{future::Future, pin::Pin, sync::Arc};

use dreamvm_resources::{
    Resource,
    inet_control::{
        SelectedInetControlError, SelectedInetControlProtocol, SelectedInetControlResult,
        SelectedInetControlSource, SelectedInetControlWait, SelectedInetMailboxDisposition,
        SelectedPausedInetControlSource, SelectedQuiescedInetControlSource,
    },
    socket_delivery::{
        ActiveMode, SocketDeliveryRegistry, SocketOwnerTransferPause, SocketOwnerTransferPauseError,
    },
};
use dreamvm_term::{
    Pid, RegionSetTermBuildRejection, RegionSetTermProjectionRejection, RegionSetTermRef,
    ResourceRef, TermBuilder,
};

use crate::{
    resource::{ListenerState, SocketInner, SocketState},
    udp::{UdpInner, UdpSocketState},
};

/// Provider lookup result before the selected process-BIF owner gate.
pub(crate) enum SelectedInetControlLookup {
    /// One live provider resource and its exact owner authority.
    Source(Box<dyn SelectedInetControlSource>),
    /// A known classic inet resource has already closed.
    Closed,
    /// The resource belongs to another provider family.
    Invalid,
}

/// Synchronous selected owner gate before provider quiescence starts.
#[doc(hidden)]
pub enum SelectedInetControlAdmission {
    /// The call completes without touching the reader or mailbox.
    Return(SelectedInetControlResult),
    /// The caller owns a live socket and the full transfer must run.
    Transfer(Box<dyn SelectedInetControlSource>),
    /// The supplied resource does not belong to this classic inet protocol.
    FallThrough,
}

/// Resolve and authorize one selected controlling-process request.
#[doc(hidden)]
pub fn admit(
    socket: ResourceRef,
    protocol: SelectedInetControlProtocol,
    caller: &Pid,
    new_owner: &Pid,
) -> SelectedInetControlAdmission {
    let source = match lookup(socket, protocol) {
        SelectedInetControlLookup::Source(source) => source,
        SelectedInetControlLookup::Closed => {
            // Loaded wrappers own their distinct closed outcomes: gen_tcp's
            // inet-db miss returns `{error, closed}`, while UDP reaches the
            // `{ok, A0} = prim_inet:getopt(...)` badmatch in inet.erl.
            return SelectedInetControlAdmission::FallThrough;
        }
        SelectedInetControlLookup::Invalid => {
            return SelectedInetControlAdmission::FallThrough;
        }
    };
    let Some(old_owner) = source.owner() else {
        return SelectedInetControlAdmission::Return(SelectedInetControlResult::Error(
            SelectedInetControlError::Einval,
        ));
    };
    if old_owner != *caller {
        return SelectedInetControlAdmission::Return(SelectedInetControlResult::Error(
            SelectedInetControlError::NotOwner,
        ));
    }
    if old_owner == *new_owner {
        return SelectedInetControlAdmission::Return(SelectedInetControlResult::Ok);
    }
    SelectedInetControlAdmission::Transfer(source)
}

fn result_atom(result: SelectedInetControlResult) -> &'static str {
    match result {
        SelectedInetControlResult::Ok => "ok",
        SelectedInetControlResult::Error(SelectedInetControlError::Badarg) => "badarg",
        SelectedInetControlResult::Error(SelectedInetControlError::Closed) => "closed",
        SelectedInetControlResult::Error(SelectedInetControlError::Einval) => "einval",
        SelectedInetControlResult::Error(SelectedInetControlError::NotOwner) => "not_owner",
    }
}

fn build_result(
    result: SelectedInetControlResult,
    builder: &mut TermBuilder<'_>,
) -> Result<(), RegionSetTermBuildRejection> {
    match result {
        SelectedInetControlResult::Ok => {
            let ok = builder.atom(erly_symbols::Atom::known("ok"))?;
            builder.select_result(ok)
        }
        SelectedInetControlResult::Error(_) => {
            let error = builder.atom(erly_symbols::Atom::known("error"))?;
            let reason = builder.atom(erly_symbols::Atom::known(result_atom(result)))?;
            let tuple = builder.tuple(&[error, reason])?;
            builder.select_result(tuple)
        }
    }
}

/// Bind one unique inet transfer wait to its destination-scoped result recipe.
#[doc(hidden)]
pub fn wait_trap(wait: SelectedInetControlWait) -> dreamvm_error::TrapFuture {
    Box::pin(async move {
        let result = wait.await;
        dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(move |builder| {
            build_result(result, builder)
        }))
    })
}

#[derive(Clone)]
enum InetControlResource {
    TcpSocket(Resource<SocketState>),
    TcpListener(Resource<ListenerState>),
    Udp(Resource<UdpSocketState>),
}

impl InetControlResource {
    fn owner(&self) -> Option<Pid> {
        match self {
            Self::TcpSocket(resource) => resource.with_value(SocketState::owner).ok().flatten(),
            Self::TcpListener(resource) => resource.with_value(ListenerState::owner).ok().flatten(),
            Self::Udp(resource) => resource.with_value(UdpSocketState::owner).ok().flatten(),
        }
    }

    fn set_owner(&self, owner: Pid) -> Result<(), ()> {
        match self {
            Self::TcpSocket(resource) => resource
                .with_value(|socket| socket.set_owner(owner))
                .map_err(drop),
            Self::TcpListener(resource) => resource
                .with_value(|listener| listener.set_owner(owner))
                .map_err(drop),
            Self::Udp(resource) => resource
                .with_value(|socket| socket.set_owner(owner))
                .map_err(drop),
        }
    }
}

struct InetControlSource {
    socket: ResourceRef,
    identity: dreamvm_resources::socket_delivery::SocketIdentity,
    protocol: SelectedInetControlProtocol,
    resource: InetControlResource,
    registry: Arc<SocketDeliveryRegistry>,
    old_owner: Option<Pid>,
}

#[derive(Clone)]
enum InetControlReader {
    Tcp(SocketInner),
    Udp(UdpInner),
    Listener,
}

impl InetControlReader {
    fn arm(&self, mode: ActiveMode) {
        match self {
            Self::Tcp(inner) => inner.arm_budget(mode),
            Self::Udp(inner) => inner.arm_budget(mode),
            Self::Listener => {}
        }
    }
}

struct QuiescedInetControlSource {
    socket: ResourceRef,
    identity: dreamvm_resources::socket_delivery::SocketIdentity,
    protocol: SelectedInetControlProtocol,
    resource: InetControlResource,
    registry: Arc<SocketDeliveryRegistry>,
    reader: InetControlReader,
    delivery_id: Option<u64>,
    old_owner: Pid,
    restore_active: ActiveMode,
    restore_on_drop: bool,
}

impl Drop for QuiescedInetControlSource {
    fn drop(&mut self) {
        if self.restore_on_drop {
            self.reader.arm(self.restore_active);
        }
    }
}

struct PausedInetControlSource {
    socket: ResourceRef,
    identity: dreamvm_resources::socket_delivery::SocketIdentity,
    identity_domain: dreamvm_term::VmIdentityDomain,
    protocol: SelectedInetControlProtocol,
    resource: InetControlResource,
    reader: InetControlReader,
    registry_pause: Option<SocketOwnerTransferPause>,
    old_owner: Pid,
    prior_active: ActiveMode,
}

fn pause_error(error: SocketOwnerTransferPauseError) -> SelectedInetControlResult {
    SelectedInetControlResult::Error(match error {
        SocketOwnerTransferPauseError::Missing | SocketOwnerTransferPauseError::SocketMismatch => {
            SelectedInetControlError::Einval
        }
        SocketOwnerTransferPauseError::NotOwner => SelectedInetControlError::NotOwner,
        SocketOwnerTransferPauseError::ProviderClosed => SelectedInetControlError::Closed,
    })
}

fn tuple_tag_is(
    message: &RegionSetTermRef<'_>,
    expected_arity: usize,
    tag: &str,
) -> Result<bool, RegionSetTermProjectionRejection> {
    if message.tuple_arity()? != Some(expected_arity) {
        return Ok(false);
    }
    message
        .with_tuple_element(0, |tag_value| tag_value.atom_name_is(tag))?
        .transpose()
        .map(Option::unwrap_or_default)
}

fn tuple_socket_identity_is(
    message: &RegionSetTermRef<'_>,
    index: usize,
    socket: &dreamvm_resources::socket_delivery::SocketIdentity,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Result<bool, RegionSetTermProjectionRejection> {
    message
        .with_tuple_element(index, |candidate| match socket {
            dreamvm_resources::socket_delivery::SocketIdentity::Port(port) => {
                let Some(original_id) = port.local_parts(domain) else {
                    return Ok(false);
                };
                candidate.as_port().map(|candidate| {
                    candidate.is_some_and(|candidate| {
                        candidate.local_parts(domain) == Some(original_id) && candidate == *port
                    })
                })
            }
            dreamvm_resources::socket_delivery::SocketIdentity::Resource(resource) => candidate
                .as_resource_ref()
                .map(|candidate| candidate.is_some_and(|candidate| candidate.ptr_eq(resource))),
        })?
        .transpose()
        .map(Option::unwrap_or_default)
}

fn raw_data_message_is(
    message: &RegionSetTermRef<'_>,
    socket: &dreamvm_resources::socket_delivery::SocketIdentity,
    domain: &dreamvm_term::VmIdentityDomain,
) -> Result<bool, RegionSetTermProjectionRejection> {
    if message.tuple_arity()? != Some(2) || !tuple_socket_identity_is(message, 0, socket, domain)? {
        return Ok(false);
    }
    message
        .with_tuple_element(1, |payload| tuple_tag_is(&payload, 2, "data"))?
        .transpose()
        .map(Option::unwrap_or_default)
}

fn classify_identity_message(
    protocol: SelectedInetControlProtocol,
    socket: &dreamvm_resources::socket_delivery::SocketIdentity,
    domain: &dreamvm_term::VmIdentityDomain,
    message: &RegionSetTermRef<'_>,
) -> Result<SelectedInetMailboxDisposition, RegionSetTermProjectionRejection> {
    let (data_tag, data_arity, closed_tag) = match protocol {
        SelectedInetControlProtocol::Tcp => ("tcp", 3, "tcp_closed"),
        SelectedInetControlProtocol::Udp => ("udp", 5, "udp_closed"),
    };
    if tuple_tag_is(message, data_arity, data_tag)?
        && tuple_socket_identity_is(message, 1, socket, domain)?
    {
        return Ok(SelectedInetMailboxDisposition::Forward);
    }
    if tuple_tag_is(message, 2, closed_tag)?
        && tuple_socket_identity_is(message, 1, socket, domain)?
    {
        return Ok(match protocol {
            SelectedInetControlProtocol::Tcp => {
                SelectedInetMailboxDisposition::ForwardAndLatchClosed
            }
            SelectedInetControlProtocol::Udp => SelectedInetMailboxDisposition::Forward,
        });
    }
    if (protocol == SelectedInetControlProtocol::Udp
        && tuple_tag_is(message, 5, "sctp")?
        && tuple_socket_identity_is(message, 1, socket, domain)?)
        || raw_data_message_is(message, socket, domain)?
        || (tuple_tag_is(message, 4, "inet_async")?
            && tuple_socket_identity_is(message, 1, socket, domain)?)
        || (tuple_tag_is(message, 3, "inet_reply")?
            && tuple_socket_identity_is(message, 1, socket, domain)?)
    {
        return Ok(SelectedInetMailboxDisposition::Forward);
    }
    Ok(SelectedInetMailboxDisposition::Keep)
}

impl SelectedInetControlSource for InetControlSource {
    fn socket(&self) -> &ResourceRef {
        &self.socket
    }

    fn protocol(&self) -> SelectedInetControlProtocol {
        self.protocol
    }

    fn owner(&self) -> Option<Pid> {
        self.old_owner.clone()
    }

    fn begin_quiesce(
        self: Box<Self>,
    ) -> Pin<
        Box<
            dyn Future<
                    Output = Result<
                        Box<dyn SelectedQuiescedInetControlSource>,
                        SelectedInetControlResult,
                    >,
                > + Send,
        >,
    > {
        Box::pin(async move {
            let Self {
                socket,
                identity,
                protocol,
                resource,
                registry,
                old_owner,
            } = *self;
            let Some(old_owner) = old_owner else {
                return Err(SelectedInetControlResult::Error(
                    SelectedInetControlError::Einval,
                ));
            };
            if resource.owner().as_ref() != Some(&old_owner) {
                return Err(SelectedInetControlResult::Error(
                    SelectedInetControlError::NotOwner,
                ));
            }
            let (reader, delivery_id) = match &resource {
                InetControlResource::TcpSocket(socket_resource) => {
                    let (inner, delivery_id) = socket_resource
                        .with_value(|socket| (socket.clone_inner(), socket.delivery_id()))
                        .map_err(|_| {
                            SelectedInetControlResult::Error(SelectedInetControlError::Closed)
                        })?;
                    (InetControlReader::Tcp(inner), delivery_id)
                }
                InetControlResource::TcpListener(_) => (InetControlReader::Listener, None),
                InetControlResource::Udp(socket_resource) => {
                    let (inner, delivery_id) = socket_resource
                        .with_value(|socket| (socket.clone_inner(), socket.delivery_id()))
                        .map_err(|_| {
                            SelectedInetControlResult::Error(SelectedInetControlError::Einval)
                        })?;
                    (InetControlReader::Udp(inner), delivery_id)
                }
            };
            let restore_active = delivery_id
                .and_then(|id| registry.active_mode(id))
                .unwrap_or(ActiveMode::Passive);
            reader.arm(ActiveMode::Passive);
            let quiesced = QuiescedInetControlSource {
                socket,
                identity,
                protocol,
                resource,
                registry,
                reader,
                delivery_id,
                old_owner,
                restore_active,
                restore_on_drop: true,
            };
            let ready = match &quiesced.reader {
                InetControlReader::Tcp(inner) => inner.quiesce_active_reader().await.is_ok(),
                InetControlReader::Udp(inner) => {
                    inner.wait_active_reader_quiescent().await;
                    !inner.is_closed()
                }
                InetControlReader::Listener => true,
            };
            if !ready {
                return Err(SelectedInetControlResult::Error(match protocol {
                    SelectedInetControlProtocol::Tcp => SelectedInetControlError::Closed,
                    SelectedInetControlProtocol::Udp => SelectedInetControlError::Einval,
                }));
            }
            Ok(Box::new(quiesced) as Box<dyn SelectedQuiescedInetControlSource>)
        })
    }
}

impl SelectedQuiescedInetControlSource for QuiescedInetControlSource {
    fn socket(&self) -> &ResourceRef {
        &self.socket
    }

    fn protocol(&self) -> SelectedInetControlProtocol {
        self.protocol
    }

    fn old_owner(&self) -> &Pid {
        &self.old_owner
    }

    fn pause_registry(
        mut self: Box<Self>,
    ) -> Result<Box<dyn SelectedPausedInetControlSource>, SelectedInetControlResult> {
        if self.resource.owner().as_ref() != Some(&self.old_owner) {
            return Err(SelectedInetControlResult::Error(
                SelectedInetControlError::NotOwner,
            ));
        }
        let registry_pause = match self.delivery_id {
            Some(id) => Some(
                self.registry
                    .pause_owner_transfer(id, &self.identity, &self.old_owner)
                    .map_err(pause_error)?,
            ),
            None => None,
        };
        let prior_active = registry_pause
            .as_ref()
            .map_or(ActiveMode::Passive, SocketOwnerTransferPause::prior_active);
        self.restore_on_drop = false;
        Ok(Box::new(PausedInetControlSource {
            socket: self.socket.clone(),
            identity: self.identity.clone(),
            identity_domain: self.registry.identity_domain().clone(),
            protocol: self.protocol,
            resource: self.resource.clone(),
            reader: self.reader.clone(),
            registry_pause,
            old_owner: self.old_owner.clone(),
            prior_active,
        }))
    }
}

impl SelectedPausedInetControlSource for PausedInetControlSource {
    fn canonical_port(&self) -> Option<&dreamvm_term::Port> {
        match &self.identity {
            dreamvm_resources::socket_delivery::SocketIdentity::Port(port) => Some(port),
            dreamvm_resources::socket_delivery::SocketIdentity::Resource(_) => None,
        }
    }

    fn socket(&self) -> &ResourceRef {
        &self.socket
    }

    fn protocol(&self) -> SelectedInetControlProtocol {
        self.protocol
    }

    fn old_owner(&self) -> &Pid {
        &self.old_owner
    }

    fn prior_active(&self) -> ActiveMode {
        self.prior_active
    }

    fn classify_message(
        &self,
        message: &RegionSetTermRef<'_>,
    ) -> Result<SelectedInetMailboxDisposition, RegionSetTermProjectionRejection> {
        classify_identity_message(
            self.protocol,
            &self.identity,
            &self.identity_domain,
            message,
        )
    }

    fn retarget(self: Box<Self>, new_owner: Pid) -> SelectedInetControlResult {
        self.retarget_with_link(new_owner, None)
    }

    fn retarget_with_link(
        self: Box<Self>,
        new_owner: Pid,
        mut transfer: Option<
            Box<dyn dreamvm_resources::inet_control::SelectedInetOwnerLinkTransfer>,
        >,
    ) -> SelectedInetControlResult {
        let Self {
            resource,
            reader,
            registry_pause,
            old_owner,
            prior_active,
            protocol,
            ..
        } = *self;
        let mut set_owner = |owner: &Pid| {
            let mut update = || resource.set_owner(owner.clone()).is_ok();
            match transfer.as_mut() {
                Some(transfer) => transfer.commit_with_owner(&mut update),
                None => update(),
            }
        };
        if let Some(pause) = registry_pause {
            if let Err(error) = pause.commit_with_owner(new_owner, &mut set_owner) {
                reader.arm(ActiveMode::Passive);
                return match error {
                    SocketOwnerTransferPauseError::ProviderClosed => {
                        SelectedInetControlResult::Error(match protocol {
                            SelectedInetControlProtocol::Tcp => SelectedInetControlError::Closed,
                            SelectedInetControlProtocol::Udp => SelectedInetControlError::Einval,
                        })
                    }
                    other => pause_error(other),
                };
            }
        } else if !set_owner(&new_owner) {
            let _ = resource.set_owner(old_owner);
            return SelectedInetControlResult::Error(match protocol {
                SelectedInetControlProtocol::Tcp => SelectedInetControlError::Closed,
                SelectedInetControlProtocol::Udp => SelectedInetControlError::Einval,
            });
        }
        reader.arm(prior_active);
        SelectedInetControlResult::Ok
    }

    fn finish_passive(
        self: Box<Self>,
        result: SelectedInetControlResult,
    ) -> SelectedInetControlResult {
        drop(self);
        result
    }
}

/// Resolve one live classic socket into its selected provider authority.
pub(crate) fn lookup(
    socket: ResourceRef,
    protocol: SelectedInetControlProtocol,
) -> SelectedInetControlLookup {
    let registry = dreamvm_resources::socket_delivery::current_or_fallback();
    // `gen_tcp` and `gen_udp` select the mailbox grammar, not the accepted
    // classic provider kind. OTP's wrappers both accept any live inet-db port;
    // the UDP entry point also serves SCTP. Keep the provider typed here while
    // retaining the called wrapper's grammar in `protocol`.
    if let Some(resource) = crate::tcp::lookup_socket(&socket) {
        let old_owner = resource.with_value(SocketState::owner).ok().flatten();
        let identity = crate::classic_port::socket_identity(&socket);
        return SelectedInetControlLookup::Source(Box::new(InetControlSource {
            socket,
            identity,
            protocol,
            resource: InetControlResource::TcpSocket(resource),
            registry,
            old_owner,
        }));
    }
    if let Some(resource) = crate::tcp::lookup_listener(&socket) {
        let old_owner = resource.with_value(ListenerState::owner).ok().flatten();
        let identity = crate::classic_port::socket_identity(&socket);
        return SelectedInetControlLookup::Source(Box::new(InetControlSource {
            socket,
            identity,
            protocol,
            resource: InetControlResource::TcpListener(resource),
            registry,
            old_owner,
        }));
    }
    if let Some(resource) = crate::udp::lookup_udp(&socket) {
        let old_owner = resource.with_value(UdpSocketState::owner).ok().flatten();
        let identity = crate::classic_port::socket_identity(&socket);
        return SelectedInetControlLookup::Source(Box::new(InetControlSource {
            socket,
            identity,
            protocol,
            resource: InetControlResource::Udp(resource),
            registry,
            old_owner,
        }));
    }
    if socket.is_closed()
        && (Resource::<SocketState>::from_resource_ref(&socket).is_ok()
            || Resource::<ListenerState>::from_resource_ref(&socket).is_ok()
            || Resource::<UdpSocketState>::from_resource_ref(&socket).is_ok())
    {
        SelectedInetControlLookup::Closed
    } else {
        SelectedInetControlLookup::Invalid
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::convert::Infallible;
    use dreamvm_gc::{ProcessHeap, Rootset};
    use dreamvm_term::{
        ExecutionWord, PreparedTermBuildPlan, SchedulerTermLease, TermBuildRootMap,
        TermDomainOwner, VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry,
    };
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    struct ListenerFixture {
        delivery_registry: Arc<SocketDeliveryRegistry>,
        old_owner: Pid,
        new_owner: Pid,
        socket: ResourceRef,
    }

    impl ListenerFixture {
        fn new() -> Self {
            let identity = VmIdentityDomain::new();
            let old_owner = identity.mint_pid(81, 0).expect("old owner");
            let new_owner = identity.mint_pid(82, 0).expect("new owner");
            let tcp_registry = Arc::new(crate::tcp::TcpRegistry::new());
            let delivery_registry = Arc::new(SocketDeliveryRegistry::new(identity.clone()));
            crate::monitor::set_current_monitor_registry(Arc::new(
                crate::InetMonitorRegistry::new_in_domain(identity),
            ));
            crate::tcp::set_current_tcp_registry(Arc::clone(&tcp_registry));
            dreamvm_resources::socket_delivery::set_current_registry(Arc::clone(
                &delivery_registry,
            ));
            let listener = block_on(tokio::net::TcpListener::bind(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                0,
            )))
            .expect("bind listener fixture");
            let address = listener.local_addr().expect("listener address");
            let state = Resource::new_unregistered(ListenerState::new(
                crate::resource::ListenerKind::Tcp(Arc::new(listener)),
                crate::resource::Endpoint::Inet(address),
                Some(old_owner.clone()),
                crate::resource::SoftOpts::default(),
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            ));
            let socket = crate::tcp::test_register_listener_on(&tcp_registry, state);
            Self {
                delivery_registry,
                old_owner,
                new_owner,
                socket,
            }
        }

        fn source(&self) -> Box<dyn SelectedInetControlSource> {
            match lookup(self.socket.clone(), SelectedInetControlProtocol::Tcp) {
                SelectedInetControlLookup::Source(source) => source,
                SelectedInetControlLookup::Closed => panic!("live listener classified closed"),
                SelectedInetControlLookup::Invalid => panic!("live listener classified invalid"),
            }
        }

        fn listener_owner(&self) -> Option<Pid> {
            crate::tcp::lookup_listener(&self.socket)
                .and_then(|resource| resource.with_value(ListenerState::owner).ok())
                .flatten()
        }
    }

    impl Drop for ListenerFixture {
        fn drop(&mut self) {
            crate::tcp::test_close_tcp_resource(&self.socket);
            dreamvm_resources::socket_delivery::clear_current_registry();
            crate::tcp::clear_current_tcp_registry();
            crate::monitor::clear_current_monitor_registry();
            let _ = &self.delivery_registry;
        }
    }

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime")
            .block_on(future)
    }

    struct ResidentMessageDomain {
        _runtime: VmIdentityRuntimeOwner,
        _owner: TermDomainOwner,
        lease: SchedulerTermLease,
    }

    fn classify_plan(
        protocol: SelectedInetControlProtocol,
        socket: &ResourceRef,
        plan: PreparedTermBuildPlan,
    ) -> SelectedInetMailboxDisposition {
        classify_identity_plan(protocol, &socket.into(), VmIdentityDomain::new(), plan)
    }

    fn classify_identity_plan(
        protocol: SelectedInetControlProtocol,
        socket: &dreamvm_resources::socket_delivery::SocketIdentity,
        identity_domain: VmIdentityDomain,
        plan: PreparedTermBuildPlan,
    ) -> SelectedInetMailboxDisposition {
        let runtime = VmIdentityRuntimeOwner::new(identity_domain.clone());
        let (owner, lease) = runtime.claim_term_domain_owner().expect("term domain");
        let domain = ResidentMessageDomain {
            _runtime: runtime,
            _owner: owner,
            lease,
        };
        let mut heap = ProcessHeap::new_in_term_domain(&domain.lease).expect("process heap");
        let mut output: ExecutionWord = heap.with_term_scope(|scope| scope.nil());
        let commit = heap
            .with_term_scope(|mut scope| {
                scope
                    .prepare_term_build(
                        &domain.lease,
                        plan,
                        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                            .expect("empty root map"),
                        |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                        |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                    )
                    .expect("message build preparation")
                    .build()
            })
            .expect("message build");
        commit.into_parts().0.publish_into(&mut output);
        heap.with_term_scope(|mut scope| {
            scope.with_term_ref(output, |message| {
                classify_identity_message(protocol, socket, &identity_domain, &message)
                    .expect("valid resident message")
            })
        })
        .expect("message lexical view")
    }

    fn tagged_socket_plan(
        tag: &'static str,
        socket: ResourceRef,
        trailing_fields: usize,
    ) -> PreparedTermBuildPlan {
        let tag = erly_symbols::Atom::from_utf8(tag.as_bytes()).expect("static atom");
        PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let mut fields = Vec::with_capacity(2 + trailing_fields);
            fields.push(builder.atom(tag.clone())?);
            fields.push(builder.resource(socket)?);
            for ordinal in 0..trailing_fields {
                fields.push(builder.small(i64::try_from(ordinal).unwrap_or_default())?);
            }
            let message = builder.tuple(&fields)?;
            builder.select_result(message)
        })
        .expect("tagged socket plan")
    }

    fn raw_data_plan(socket: ResourceRef) -> PreparedTermBuildPlan {
        let data = erly_symbols::Atom::from_utf8(b"data").expect("static atom");
        PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let socket = builder.resource(socket)?;
            let data = builder.atom(data)?;
            let value = builder.small(17)?;
            let payload = builder.tuple(&[data, value])?;
            let message = builder.tuple(&[socket, payload])?;
            builder.select_result(message)
        })
        .expect("raw data plan")
    }

    #[test]
    fn listener_transfer_retargets_exact_live_owner() {
        let fixture = ListenerFixture::new();
        let source = fixture.source();
        assert_eq!(source.owner(), Some(fixture.old_owner.clone()));

        let quiesced = block_on(source.begin_quiesce()).expect("listener quiescence");
        assert_eq!(quiesced.old_owner(), &fixture.old_owner);
        let paused = quiesced.pause_registry().expect("listener pause");
        assert_eq!(paused.prior_active(), ActiveMode::Passive);
        assert_eq!(
            paused.retarget(fixture.new_owner.clone()),
            SelectedInetControlResult::Ok
        );
        assert_eq!(fixture.listener_owner(), Some(fixture.new_owner.clone()));
    }

    #[test]
    fn self_transfer_returns_without_quiescing_listener() {
        let fixture = ListenerFixture::new();
        assert!(matches!(
            admit(
                fixture.socket.clone(),
                SelectedInetControlProtocol::Tcp,
                &fixture.old_owner,
                &fixture.old_owner,
            ),
            SelectedInetControlAdmission::Return(SelectedInetControlResult::Ok)
        ));
        assert!(matches!(
            admit(
                fixture.socket.clone(),
                SelectedInetControlProtocol::Udp,
                &fixture.old_owner,
                &fixture.old_owner,
            ),
            SelectedInetControlAdmission::Return(SelectedInetControlResult::Ok)
        ));
        assert_eq!(fixture.listener_owner(), Some(fixture.old_owner.clone()));
    }

    #[test]
    fn unique_ack_wait_maps_to_one_destination_resume_recipe() {
        let (ack, wait) = dreamvm_resources::inet_control::SelectedInetControlAck::channel();
        let trap = wait_trap(wait);
        ack.complete(SelectedInetControlResult::Ok);

        assert!(matches!(
            block_on(trap),
            dreamvm_error::TrapCompletion::Resume(_)
        ));
    }

    #[test]
    fn nonowner_admission_returns_not_owner_without_quiescing() {
        let fixture = ListenerFixture::new();
        assert!(matches!(
            admit(
                fixture.socket.clone(),
                SelectedInetControlProtocol::Tcp,
                &fixture.new_owner,
                &fixture.new_owner,
            ),
            SelectedInetControlAdmission::Return(SelectedInetControlResult::Error(
                SelectedInetControlError::NotOwner
            ))
        ));
        assert_eq!(fixture.listener_owner(), Some(fixture.old_owner.clone()));
    }

    #[test]
    fn source_snapshot_rejects_a_concurrent_nonowner_transition() {
        let fixture = ListenerFixture::new();
        let source = fixture.source();
        crate::tcp::lookup_listener(&fixture.socket)
            .expect("listener resource")
            .with_value(|listener| listener.set_owner(fixture.new_owner.clone()))
            .expect("open listener");

        assert!(matches!(
            block_on(source.begin_quiesce()),
            Err(SelectedInetControlResult::Error(
                SelectedInetControlError::NotOwner
            ))
        ));
        assert_eq!(fixture.listener_owner(), Some(fixture.new_owner.clone()));
    }

    #[test]
    fn failed_target_completion_keeps_listener_old_owned_and_passive() {
        let fixture = ListenerFixture::new();
        let source = fixture.source();
        let quiesced = block_on(source.begin_quiesce()).expect("listener quiescence");
        let paused = quiesced.pause_registry().expect("listener pause");

        assert_eq!(
            paused.finish_passive(SelectedInetControlResult::Error(
                SelectedInetControlError::Badarg,
            )),
            SelectedInetControlResult::Error(SelectedInetControlError::Badarg)
        );
        assert_eq!(fixture.listener_owner(), Some(fixture.old_owner.clone()));
    }

    #[test]
    fn closed_listener_is_not_reopened_as_a_transfer_source() {
        let fixture = ListenerFixture::new();
        crate::tcp::test_close_tcp_resource(&fixture.socket);

        assert!(matches!(
            lookup(fixture.socket.clone(), SelectedInetControlProtocol::Tcp),
            SelectedInetControlLookup::Closed
        ));
    }

    #[test]
    fn foreign_resource_is_invalid_for_both_classic_protocols() {
        let socket = Resource::new_unregistered(()).as_resource_ref();
        assert!(matches!(
            lookup(socket.clone(), SelectedInetControlProtocol::Tcp),
            SelectedInetControlLookup::Invalid
        ));
        assert!(matches!(
            lookup(socket, SelectedInetControlProtocol::Udp),
            SelectedInetControlLookup::Invalid
        ));
    }

    #[test]
    fn udp_reader_quiescence_preserves_true_once_and_multi_modes_across_retarget() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("test runtime");
        let identity = VmIdentityDomain::new();
        let delivery_registry = Arc::new(SocketDeliveryRegistry::new(identity.clone()));
        let monitors = Arc::new(crate::InetMonitorRegistry::new_in_domain(identity.clone()));
        let udp_registry = Arc::new(crate::udp::UdpRegistry::new());
        dreamvm_resources::socket_delivery::set_current_registry(Arc::clone(&delivery_registry));
        crate::udp::set_current_udp_registry(Arc::clone(&udp_registry));

        for (at, prior_active) in [ActiveMode::True, ActiveMode::Once, ActiveMode::Multi(3)]
            .into_iter()
            .enumerate()
        {
            let old_owner = identity
                .mint_pid(83 + u32::try_from(at * 2).unwrap(), 0)
                .expect("old owner");
            let new_owner = identity
                .mint_pid(84 + u32::try_from(at * 2).unwrap(), 0)
                .expect("new owner");
            let socket = runtime
                .block_on(tokio::net::UdpSocket::bind(SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                    0,
                )))
                .expect("bind UDP fixture");
            let state = Resource::new_unregistered(UdpSocketState::with_mode(
                crate::resource::DatagramSocket::Inet(socket),
                Some(old_owner.clone()),
                false,
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            ));
            let (_, socket) = crate::udp::register_udp(state.clone());
            let delivery_id = delivery_registry
                .register(
                    old_owner.clone(),
                    socket.clone(),
                    dreamvm_resources::socket_delivery::SocketKind::Udp,
                )
                .expect("local UDP delivery registration");
            assert!(delivery_registry.arm(delivery_id, prior_active, old_owner.clone(), None,));
            state
                .with_value(|socket| socket.set_delivery_id(delivery_id))
                .expect("open UDP resource");

            assert!(matches!(
                admit(
                    socket.clone(),
                    SelectedInetControlProtocol::Tcp,
                    &old_owner,
                    &old_owner,
                ),
                SelectedInetControlAdmission::Return(SelectedInetControlResult::Ok)
            ));

            let source = match lookup(socket, SelectedInetControlProtocol::Udp) {
                SelectedInetControlLookup::Source(source) => source,
                _ => panic!("registered UDP socket did not resolve"),
            };
            let quiesced = runtime
                .block_on(source.begin_quiesce())
                .expect("idle UDP reader quiesces");
            assert_eq!(
                delivery_registry.active_mode(delivery_id),
                Some(prior_active),
                "reader quiescence must not establish the registry cutoff"
            );
            let paused = quiesced.pause_registry().expect("registry cutoff");
            assert_eq!(paused.prior_active(), prior_active);
            assert_eq!(
                delivery_registry.active_mode(delivery_id),
                Some(ActiveMode::Passive)
            );
            assert_eq!(
                paused.retarget(new_owner.clone()),
                SelectedInetControlResult::Ok
            );
            assert_eq!(
                delivery_registry.active_mode(delivery_id),
                Some(prior_active)
            );
            assert_eq!(
                state.with_value(UdpSocketState::owner).expect("open UDP"),
                Some(new_owner)
            );

            crate::udp::close_selected_udp_resource(&state.as_resource_ref(), &monitors);
        }
        crate::udp::clear_current_udp_registry();
        dreamvm_resources::socket_delivery::clear_current_registry();
    }

    #[test]
    fn tcp_mailbox_classifier_matches_only_the_otp_forwarding_grammar() {
        let socket = Resource::new_unregistered(()).as_resource_ref();
        let other = Resource::new_unregistered(()).as_resource_ref();
        for (tag, trailing) in [("tcp", 1), ("inet_async", 2), ("inet_reply", 1)] {
            assert_eq!(
                classify_plan(
                    SelectedInetControlProtocol::Tcp,
                    &socket,
                    tagged_socket_plan(tag, socket.clone(), trailing),
                ),
                SelectedInetMailboxDisposition::Forward,
                "{tag} belongs to the TCP ownership stream"
            );
        }
        assert_eq!(
            classify_plan(
                SelectedInetControlProtocol::Tcp,
                &socket,
                tagged_socket_plan("tcp_closed", socket.clone(), 0),
            ),
            SelectedInetMailboxDisposition::ForwardAndLatchClosed
        );
        assert_eq!(
            classify_plan(
                SelectedInetControlProtocol::Tcp,
                &socket,
                raw_data_plan(socket.clone()),
            ),
            SelectedInetMailboxDisposition::Forward
        );
        for (tag, trailing) in [("tcp_error", 1), ("tcp_passive", 0), ("udp", 3)] {
            assert_eq!(
                classify_plan(
                    SelectedInetControlProtocol::Tcp,
                    &socket,
                    tagged_socket_plan(tag, socket.clone(), trailing),
                ),
                SelectedInetMailboxDisposition::Keep,
                "{tag} is excluded from the TCP ownership stream"
            );
        }
        assert_eq!(
            classify_plan(
                SelectedInetControlProtocol::Tcp,
                &socket,
                tagged_socket_plan("tcp", other, 1),
            ),
            SelectedInetMailboxDisposition::Keep
        );
        for (same_vm, expected) in [
            (true, SelectedInetMailboxDisposition::Forward),
            (false, SelectedInetMailboxDisposition::Keep),
        ] {
            let domain = VmIdentityDomain::new();
            let local = domain.mint_port(77).expect("local socket identity");
            let expected_socket = if same_vm {
                local.clone()
            } else {
                VmIdentityDomain::new()
                    .mint_port(77)
                    .expect("foreign equal-wire identity")
            };
            assert_eq!(local, expected_socket);
            let candidate = local;
            let plan = PreparedTermBuildPlan::build(0, move |builder, _| {
                let tag = builder.atom(erly_symbols::Atom::known("tcp"))?;
                let socket = builder.port(candidate)?;
                let payload = builder.nil()?;
                let message = builder.tuple(&[tag, socket, payload])?;
                builder.select_result(message)
            })
            .expect("canonical port message plan");
            assert_eq!(
                classify_identity_plan(
                    SelectedInetControlProtocol::Tcp,
                    &dreamvm_resources::socket_delivery::SocketIdentity::Port(expected_socket),
                    domain.clone(),
                    plan,
                ),
                expected
            );
        }
    }

    #[test]
    fn udp_mailbox_classifier_matches_only_the_otp_forwarding_grammar() {
        let socket = Resource::new_unregistered(()).as_resource_ref();
        let other = Resource::new_unregistered(()).as_resource_ref();
        for (tag, trailing) in [
            ("udp", 3),
            ("sctp", 3),
            ("udp_closed", 0),
            ("inet_async", 2),
            ("inet_reply", 1),
        ] {
            assert_eq!(
                classify_plan(
                    SelectedInetControlProtocol::Udp,
                    &socket,
                    tagged_socket_plan(tag, socket.clone(), trailing),
                ),
                SelectedInetMailboxDisposition::Forward,
                "{tag} belongs to the UDP ownership stream"
            );
        }
        assert_eq!(
            classify_plan(
                SelectedInetControlProtocol::Udp,
                &socket,
                raw_data_plan(socket.clone()),
            ),
            SelectedInetMailboxDisposition::Forward
        );
        for (tag, trailing) in [("udp_error", 1), ("udp_passive", 0), ("tcp", 1)] {
            assert_eq!(
                classify_plan(
                    SelectedInetControlProtocol::Udp,
                    &socket,
                    tagged_socket_plan(tag, socket.clone(), trailing),
                ),
                SelectedInetMailboxDisposition::Keep,
                "{tag} is excluded from the UDP ownership stream"
            );
        }
        assert_eq!(
            classify_plan(
                SelectedInetControlProtocol::Udp,
                &socket,
                tagged_socket_plan("udp", other, 3),
            ),
            SelectedInetMailboxDisposition::Keep
        );
    }
}
