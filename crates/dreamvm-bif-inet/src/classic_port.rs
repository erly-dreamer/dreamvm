//! Same-resource classic socket ownership for the canonical port table.

use crate::resource::{ListenerState, SocketState};
use crate::udp::UdpSocketState;
use dreamvm_resources::{Resource, WeakResource};
use dreamvm_term::{Pid, ResourceRef};

/// Typed strong owner for a canonical classic port's existing socket resource.
/// No socket state is copied and no provider registry is consulted.
#[doc(hidden)]
pub(crate) enum ClassicResource {
    /// Existing TCP listener allocation.
    Listener(Resource<ListenerState>),
    /// Existing connected TCP allocation.
    Connected(Resource<SocketState>),
    /// Existing UDP allocation.
    Datagram(Resource<UdpSocketState>),
}

/// The original resource and its exact VM delivery and monitor routes.
#[doc(hidden)]
pub struct ClassicPortResource {
    resource: ClassicResource,
    membership: std::sync::Arc<dyn dreamvm_resources::port_membership::SelectedPortMembership>,
    route: crate::ClassicBirthRegistry,
    port: dreamvm_term::Port,
    identity_domain: dreamvm_term::VmIdentityDomain,
    monitors: std::sync::Arc<crate::monitor::InetMonitorRegistry>,
    deliveries: std::sync::Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    name_override: std::sync::Mutex<Option<crate::resource::Endpoint>>,
    peer_override: std::sync::Mutex<Option<crate::resource::Endpoint>>,
}

#[derive(Clone)]
enum WeakClassicResource {
    Listener(WeakResource<ListenerState>),
    Connected(WeakResource<SocketState>),
    Datagram(WeakResource<UdpSocketState>),
}

/// Source-free provider permission for one target-ordered primitive connect.
/// The original canonical Live graph and serving VM delivery lender remain the
/// publication authorities; this token contains only weak locators and scalars.
#[doc(hidden)]
pub struct PreparedClassicTargetConnect {
    resource: WeakClassicResource,
    deliveries: std::sync::Weak<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    delivery_id: Option<u64>,
    identity_domain: dreamvm_term::VmIdentityDomain,
    port: dreamvm_term::Port,
}

impl PreparedClassicTargetConnect {
    /// Commit through the original graph fence and current VM delivery lender.
    /// The graph callback must verify the original Live row before invoking
    /// its provider callback and keep that loan until the callback returns.
    /// This retains the original canonical resource through temporary upgrades.
    pub fn commit_with_graph(
        &self,
        deliveries: &std::sync::Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
        new_owner: &Pid,
        expected_owner: Option<&Pid>,
        graph_commit: impl FnOnce(&mut dyn FnMut() -> bool) -> bool,
    ) -> bool {
        if new_owner.local_parts(&self.identity_domain).is_none()
            || self.port.local_parts(&self.identity_domain).is_none()
        {
            return false;
        }
        if !std::sync::Weak::ptr_eq(&self.deliveries, &std::sync::Arc::downgrade(deliveries)) {
            return false;
        }
        let mut update = || match &self.resource {
            WeakClassicResource::Listener(resource) => resource.upgrade().is_some_and(|resource| {
                resource
                    .with_value(|state| {
                        if expected_owner.is_some_and(|owner| state.owner().as_ref() != Some(owner))
                        {
                            return false;
                        }
                        state.set_owner(new_owner.clone());
                        true
                    })
                    .unwrap_or(false)
            }),
            WeakClassicResource::Connected(resource) => {
                resource.upgrade().is_some_and(|resource| {
                    resource
                        .with_value(|state| {
                            if expected_owner
                                .is_some_and(|owner| state.owner().as_ref() != Some(owner))
                            {
                                return false;
                            }
                            state.set_owner(new_owner.clone());
                            true
                        })
                        .unwrap_or(false)
                })
            }
            WeakClassicResource::Datagram(resource) => resource.upgrade().is_some_and(|resource| {
                resource
                    .with_value(|state| {
                        if expected_owner.is_some_and(|owner| state.owner().as_ref() != Some(owner))
                        {
                            return false;
                        }
                        state.set_owner(new_owner.clone());
                        true
                    })
                    .unwrap_or(false)
            }),
        };
        let commit = || graph_commit(&mut update);
        match self.delivery_id {
            Some(id) => {
                deliveries.connect_owner_with_provider(id, &self.port, new_owner.clone(), commit)
            }
            None => commit(),
        }
    }
}

/// Weak lookup of the original allocation published under one exact port.
/// This is a provider locator, not live port membership or an owner route.
#[derive(Clone)]
#[doc(hidden)]
pub struct ClassicPortLocator {
    identity_domain: dreamvm_term::VmIdentityDomain,
    port: dreamvm_term::Port,
    resource: WeakClassicResource,
    membership: std::sync::Arc<dyn dreamvm_resources::port_membership::SelectedPortMembership>,
}

impl ClassicPortLocator {
    /// Check the original VM identity without upgrading resource ownership.
    #[must_use]
    pub fn matches_port(&self, port: &dreamvm_term::Port) -> bool {
        &self.port == port
            && port
                .local_parts(&self.identity_domain)
                .is_some_and(|id| self.membership.is_live(id))
    }

    /// Resolve only the exact published identity while its backing survives.
    /// The canonical table and provider operation still qualify live state.
    #[must_use]
    pub fn resolve(&self, port: &dreamvm_term::Port) -> Option<ResourceRef> {
        if !self.matches_port(port) {
            return None;
        }
        match &self.resource {
            WeakClassicResource::Listener(resource) => resource
                .upgrade()
                .map(|resource| resource.as_resource_ref()),
            WeakClassicResource::Connected(resource) => resource
                .upgrade()
                .map(|resource| resource.as_resource_ref()),
            WeakClassicResource::Datagram(resource) => resource
                .upgrade()
                .map(|resource| resource.as_resource_ref()),
        }
    }
}

/// Scalar observation from the canonical classic resource, without wire-stat substitution.
#[doc(hidden)]
pub struct ClassicPortInfoSnapshot {
    /// Current controlling process in the same native state.
    pub owner: Pid,
    /// Actual driver name.
    pub name: &'static str,
    /// Accepted driver input bytes.
    pub input: u64,
    /// Accepted driver command bytes.
    pub output: u64,
    /// Actual queued output remainder.
    pub queue: u64,
}

/// Preadmitted driver reply and original output-empty associations.
/// The caller installs its saved completion before committing this value.
#[doc(hidden)]
pub struct PreparedClassicOutputSubscriptions {
    reply: Vec<u8>,
    subscriptions: Option<crate::resource::PreparedOutputSubscriptions>,
}

impl PreparedClassicOutputSubscriptions {
    /// Capture queue quantity and install duplicate associations once.
    /// Unused zero-quantity credits retire here outside resident loans.
    #[must_use]
    pub fn commit(mut self) -> Vec<u8> {
        let quantity = if let Some(subscriptions) = self.subscriptions.take() {
            let (quantity, unused) = subscriptions.commit();
            drop(unused);
            quantity
        } else {
            0
        };
        if self.reply.first() == Some(&1) {
            for field in self
                .reply
                .get_mut(1..)
                .unwrap_or_default()
                .as_chunks_mut::<5>()
                .0
            {
                field[1..].copy_from_slice(&quantity.to_be_bytes());
            }
        }
        self.reply
    }
}

/// The original resolved UDP CONNECT host body, independent of its caller.
#[doc(hidden)]
pub struct PreparedClassicDatagramConnect {
    future:
        std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), erly_symbols::Atom>> + Send>>,
}
impl PreparedClassicDatagramConnect {
    /// Poll only the admitted same-descriptor reconnect operation.
    pub fn poll(
        &mut self,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), erly_symbols::Atom>> {
        self.future.as_mut().poll(context)
    }
}

/// Original classic TCP busy observation, with no accepted command payload.
#[doc(hidden)]
pub struct ClassicTcpBusyOutput {
    inner: crate::resource::SocketInner,
    cohort: std::sync::Arc<crate::resource::SocketOutputCohort>,
}

impl ClassicTcpBusyOutput {
    /// Wait for this same busy cohort to drain, close or be revoked.
    pub async fn drained(self) {
        loop {
            let changed = self.cohort.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let closed = self.inner.shutdown.notified();
            tokio::pin!(closed);
            closed.as_mut().enable();
            let busy = self
                .inner
                .stats
                .history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .output_busy;
            if !busy
                || self.cohort.is_revoked()
                || self.inner.closed.load(std::sync::atomic::Ordering::Acquire)
            {
                return;
            }
            tokio::select! { () = &mut changed => {}, () = &mut closed => {} }
        }
    }
}

impl ClassicPortResource {
    /// Capture only the original current TCP busy flag before command decoding.
    #[must_use]
    pub fn selected_busy_output(&self) -> Option<ClassicTcpBusyOutput> {
        let ClassicResource::Connected(socket) = &self.resource else {
            return None;
        };
        let inner = socket.with_value(SocketState::clone_inner).ok()?;
        let history = inner
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !history.output_busy {
            return None;
        }
        let cohort = std::sync::Arc::clone(&history.output_cohort);
        drop(history);
        Some(ClassicTcpBusyOutput { inner, cohort })
    }

    /// Prepare linked UDP CONNECT without executing or resolving another socket.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "allocation refusal retains original Home bytes"
    )]
    pub fn prepare_datagram_connect(
        &self,
        data: &[u8],
    ) -> Result<Result<PreparedClassicDatagramConnect, erly_symbols::Atom>, ()> {
        let einval = erly_symbols::Atom::known("einval");
        let ClassicResource::Datagram(socket) = &self.resource else {
            return Ok(Err(einval));
        };
        let inner = match socket.with_value(UdpSocketState::clone_inner) {
            Ok(inner) => inner,
            Err(_) => return Ok(Err(erly_symbols::Atom::known("closed"))),
        };
        if data.is_empty() {
            self.set_peer_override(None);
            let future = crate::udp::linked_datagram_disconnect(inner)?;
            return Ok(Ok(PreparedClassicDatagramConnect {
                future: Box::pin(future),
            }));
        }
        if data.len() < 6 {
            return Ok(Err(einval));
        }
        let family = match inner.observed_local_endpoint() {
            Some(crate::resource::Endpoint::Inet(address)) if address.is_ipv4() => Some(1),
            Some(crate::resource::Endpoint::Inet(_)) => Some(2),
            Some(crate::resource::Endpoint::Unix(_)) => Some(5),
            None => return Ok(Err(einval)),
        };
        let address = match crate::inet_driver_selected::linked_address(&data[4..], family) {
            Ok((address, _)) => address,
            Err(_) => return Ok(Err(einval)),
        };
        let Some(endpoint) = crate::resource::socket2_endpoint(address) else {
            return Ok(Err(einval));
        };
        let future = crate::udp::linked_datagram_connect(inner, endpoint)?;
        Ok(Ok(PreparedClassicDatagramConnect {
            future: Box::pin(future),
        }))
    }

    /// Admit PACKET_REQ_RECV through the original datagram passive slot.
    #[doc(hidden)]
    pub fn prepare_datagram_receive(
        &self,
        timeout: Option<u64>,
    ) -> Result<crate::udp::PreparedClassicDatagramReceive, erly_symbols::Atom> {
        match &self.resource {
            ClassicResource::Datagram(socket) => {
                crate::udp::prepare_classic_datagram_receive(socket, timeout)
            }
            _ => Err(erly_symbols::Atom::known("einval")),
        }
    }

    /// Admit raw TCP RECV through the same original passive slot and framing.
    #[doc(hidden)]
    pub fn prepare_tcp_receive(
        &self,
        length: i32,
        timeout: Option<u64>,
    ) -> Result<crate::tcp::PreparedClassicTcpReceive, erly_symbols::Atom> {
        match &self.resource {
            ClassicResource::Connected(socket) => {
                crate::tcp::prepare_classic_tcp_receive(socket, length, timeout)
            }
            _ => Err(erly_symbols::Atom::known("enotconn")),
        }
    }

    /// Validate canonical RECV without admitting another input or passive slot.
    #[doc(hidden)]
    pub fn prepare_banked_tcp_receive(
        &self,
        data: &[u8],
    ) -> Result<crate::tcp::ClassicTcpReceiveRequest, erly_symbols::Atom> {
        match &self.resource {
            ClassicResource::Connected(socket) => {
                crate::tcp::prepare_banked_classic_tcp_receive(socket, data)
            }
            _ => Err(erly_symbols::Atom::known("enotconn")),
        }
    }

    /// Validate canonical CONNECT without borrowing or starting a native writer.
    #[doc(hidden)]
    pub fn prepare_banked_tcp_connect(
        &self,
        data: &[u8],
    ) -> Result<crate::ClassicTcpConnectRequest, erly_symbols::Atom> {
        match &self.resource {
            ClassicResource::Connected(socket) => {
                crate::ClassicTcpConnectRequest::prepare(socket, data)
            }
            _ => Err(erly_symbols::Atom::known("exbadport")),
        }
    }

    /// Clone only the original canonical driver's existing notice route.
    #[doc(hidden)]
    #[must_use]
    pub fn delivery_registry(
        &self,
    ) -> std::sync::Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry> {
        std::sync::Arc::clone(&self.deliveries)
    }

    /// Retain the original canonical allocation's reply and publication routes.
    #[doc(hidden)]
    #[must_use]
    #[allow(
        clippy::type_complexity,
        reason = "these are the original independent registry, monitor and delivery capabilities"
    )]
    pub fn io_reply_routes(
        &self,
    ) -> (
        crate::ClassicBirthRegistry,
        std::sync::Arc<crate::monitor::InetMonitorRegistry>,
        std::sync::Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    ) {
        (
            self.route.clone(),
            self.monitors.clone(),
            self.deliveries.clone(),
        )
    }

    /// Prepare accept using this original typed listener and its captured VM routes.
    /// No derived registry or executing-provider TLS is used for the Home callback.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "the original host plan and original monitor route remain distinct"
    )]
    pub fn prepare_async_accept(
        &self,
        caller: &Pid,
        timeout: Option<u64>,
        handle: tokio::runtime::Handle,
    ) -> Result<
        (
            crate::ClassicTcpAcceptRequest,
            std::sync::Arc<crate::monitor::InetMonitorRegistry>,
        ),
        crate::ClassicBirthFailure,
    > {
        if caller.local_parts(&self.identity_domain).is_none() {
            return Err(crate::ClassicBirthFailure::Raise(
                dreamvm_bif_traits::ExceptionSpec::Badarg,
            ));
        }
        let ClassicResource::Connected(resource) = &self.resource else {
            return Err(crate::ClassicBirthFailure::Error(
                erly_symbols::Atom::known("einval"),
            ));
        };
        let crate::ClassicBirthRegistry::Tcp(registry) = &self.route else {
            unreachable!("a TCP listener retains its original TCP route");
        };
        let (accounting, accepting) = resource
            .with_value(|state| {
                let inner = state.inner();
                (
                    state.io_accounting(),
                    !inner.closed.load(std::sync::atomic::Ordering::Acquire)
                        && matches!(
                            *inner.role.lock().expect("TCP role mutex poisoned"),
                            crate::resource::TcpRole::Listening
                                | crate::resource::TcpRole::Accepting
                                | crate::resource::TcpRole::MultiAccepting
                        ),
                )
            })
            .map_err(|_| crate::ClassicBirthFailure::Error(erly_symbols::Atom::known("closed")))?;
        if !accepting {
            return Err(crate::ClassicBirthFailure::Error(
                erly_symbols::Atom::known("einval"),
            ));
        }
        let family = match self.backend_module() {
            Some("inet6_tcp") => crate::ClassicTcpFamily::Inet6,
            Some("local_tcp") => crate::ClassicTcpFamily::Local,
            _ => crate::ClassicTcpFamily::Inet,
        };
        let context = crate::ClassicBirthContext {
            tcp_callback: crate::ClassicTcpCallback::new(),
            owner: Some(caller.clone()),
            activity: None,
            identity: None,
            accounting,
            deliveries: std::sync::Arc::clone(&self.deliveries),
            handle,
        };
        let plan = crate::ClassicTcpAcceptRequest::prepare(
            resource.clone(),
            timeout,
            context,
            std::sync::Arc::clone(registry),
            family,
        );
        Ok((plan, std::sync::Arc::clone(&self.monitors)))
    }

    /// Borrow the captured original UDP delivery route before callback admission.
    #[doc(hidden)]
    pub fn datagram_delivery_route(
        &self,
    ) -> Option<std::sync::Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>> {
        matches!(self.resource, ClassicResource::Datagram(_))
            .then(|| std::sync::Arc::clone(&self.deliveries))
    }

    /// Prepare the private INET_REQ_SUBSCRIBE byte protocol from the loaded
    /// prim_inet encoder. No mailbox, socket, or subscription is changed.
    ///
    /// # Errors
    /// Allocation refusal leaves driver effects uncommitted.
    #[doc(hidden)]
    pub fn prepare_output_subscriptions(
        &self,
        caller: &Pid,
        data: &[u8],
    ) -> Result<PreparedClassicOutputSubscriptions, std::collections::TryReserveError> {
        let mut reply = Vec::new();
        // inet_ctl rejects oversized encoded replies before any subscription.
        if data
            .len()
            .checked_mul(5)
            .and_then(|len| len.checked_add(1))
            .is_none_or(|len| len > 64 * 1024)
        {
            return Ok(PreparedClassicOutputSubscriptions {
                reply,
                subscriptions: None,
            });
        }
        let valid_prefix = data.iter().take_while(|code| **code == 1).count();
        if valid_prefix != data.len() {
            // inet_subscribe saves a valid prefix before rejecting a later ID.
            reply.try_reserve_exact(7)?;
            reply.extend_from_slice(b"\0einval");
        } else {
            let capacity = data.len().checked_mul(5).and_then(|len| len.checked_add(1));
            // try_reserve supplies the canonical capacity-overflow refusal.
            reply.try_reserve_exact(capacity.unwrap_or(usize::MAX))?;
            reply.push(1);
            for _ in data {
                reply.extend_from_slice(&[1, 0, 0, 0, 0]);
            }
        }
        let stats = match &self.resource {
            ClassicResource::Connected(resource) => resource
                .with_value(|state| state.inner().stats.clone())
                .ok(),
            ClassicResource::Listener(_) | ClassicResource::Datagram(_) => None,
        };
        let subscriptions = if let Some(stats) = stats.filter(|_| valid_prefix != 0) {
            let mut notices = Vec::new();
            notices.try_reserve_exact(valid_prefix)?;
            for _ in 0..valid_prefix {
                notices.push(
                    self.deliveries
                        .prepare_empty_out_notice(caller.clone(), self.port.clone())?,
                );
            }
            Some(
                crate::resource::PreparedOutputSubscriptions::try_new(stats, notices).map_err(
                    |(error, notices)| {
                        drop(notices);
                        error
                    },
                )?,
            )
        } else {
            None
        };
        Ok(PreparedClassicOutputSubscriptions {
            reply,
            subscriptions,
        })
    }

    /// Observe the family module used by inet_db in this exact backing.
    /// This borrows immutable birth metadata before publication loans.
    #[must_use]
    pub fn backend_module(&self) -> Option<&'static str> {
        match &self.resource {
            ClassicResource::Listener(resource) => resource
                .with_value(ListenerState::classic_backend_module)
                .ok()
                .flatten(),
            ClassicResource::Connected(resource) => resource
                .with_value(SocketState::classic_backend_module)
                .ok()
                .flatten(),
            ClassicResource::Datagram(resource) => resource
                .with_value(UdpSocketState::classic_backend_module)
                .ok()
                .flatten(),
        }
    }

    /// Observe the canonical backing required by a completed linked setup.
    #[doc(hidden)]
    #[must_use]
    pub fn matches_linked_setup(&self, operation: u32) -> bool {
        match (operation, &self.resource) {
            (0x03f1_a303 | 0x03f1_a30d | 0x03f1_a32a, ClassicResource::Connected(_))
            | (
                0x03f1_a306 | 0x03f1_a303 | 0x03f1_a30d | 0x03f1_a302,
                ClassicResource::Datagram(_),
            )
            | (0x03f1_a31b, ClassicResource::Listener(_)) => true,
            (0x03f1_a31b, ClassicResource::Connected(resource)) => resource
                .with_value(|state| {
                    matches!(
                        *state.inner().role.lock().expect("TCP role mutex poisoned"),
                        crate::resource::TcpRole::Listening
                            | crate::resource::TcpRole::Accepting
                            | crate::resource::TcpRole::MultiAccepting
                    )
                })
                .unwrap_or(false),
            _ => false,
        }
    }

    /// Keep the original TCP receive reply behind its first actual read attempt.
    #[doc(hidden)]
    #[must_use]
    pub fn tcp_receive_admission_pending(&self) -> bool {
        match &self.resource {
            ClassicResource::Connected(socket) => socket
                .with_value(|state| state.inner().socket_fd.read_admission_pending())
                .unwrap_or(false),
            _ => false,
        }
    }

    /// Keep the original UDP token reply behind its actual first callback.
    #[doc(hidden)]
    #[must_use]
    pub fn datagram_receive_admission_pending(&self) -> bool {
        match &self.resource {
            ClassicResource::Datagram(socket) => socket
                .with_value(|state| state.inner().passive_receive.admission_pending())
                .unwrap_or(false),
            _ => false,
        }
    }

    /// Observe the same live backing's owner, driver counters, and output queue.
    /// Missing activity custody or inaccessible native state refuses the snapshot.
    #[must_use]
    pub fn info_snapshot(&self) -> Option<ClassicPortInfoSnapshot> {
        let capture = |owner: Option<Pid>,
                       name,
                       source: Option<&dreamvm_resources::port_profile::PortActivitySource>,
                       queue| {
            let owner = owner?;
            let counters = source?.io_snapshot();
            Some(ClassicPortInfoSnapshot {
                owner,
                name,
                input: counters.input,
                output: counters.output,
                queue,
            })
        };
        match &self.resource {
            ClassicResource::Connected(resource) => resource
                .with_value(|state| {
                    capture(
                        state.owner(),
                        "tcp_inet",
                        state.classic_activity(),
                        state.inner().stats.pending_output_bytes(),
                    )
                })
                .ok()
                .flatten(),
            ClassicResource::Listener(resource) => resource
                .with_value(|state| {
                    // A listening driver never enqueues output data.
                    capture(state.owner(), "tcp_inet", state.classic_activity(), 0)
                })
                .ok()
                .flatten(),
            ClassicResource::Datagram(resource) => resource
                .with_value(|state| {
                    // inet_drv packet_inet_output sends directly, without driver_enq.
                    capture(state.owner(), "udp_inet", state.classic_activity(), 0)
                })
                .ok()
                .flatten(),
        }
    }

    /// Retain this already closed driver's original Home until output drains.
    /// Registration and the queue check share its existing history loan, so a
    /// final write cannot pass between the check and notification admission.
    #[doc(hidden)]
    #[must_use]
    pub fn retain_output_flush(&self, notify: &std::sync::Arc<tokio::sync::Notify>) -> bool {
        let ClassicResource::Connected(resource) = &self.resource else {
            return false;
        };
        let Ok(inner) = resource.with_value(SocketState::clone_inner) else {
            return false;
        };
        crate::resource::retain_output_flush_notify(&inner, notify)
    }

    /// Cancel accepted output when its closed Home is torn down.
    /// This does not replay close callbacks or alter borrowed donor ownership.
    #[doc(hidden)]
    pub fn stop_output_flush(&self) {
        let ClassicResource::Connected(resource) = &self.resource else {
            return;
        };
        let Ok(inner) = resource.with_value(SocketState::clone_inner) else {
            return;
        };
        crate::resource::stop_output_flush(&inner);
    }

    /// Release the value of this closed canonical resource at final retirement.
    /// A flushing Port keeps that same value available for scheduled queries.
    #[doc(hidden)]
    pub fn finish_output_flush(&self) {
        let ClassicResource::Connected(resource) = &self.resource else {
            return;
        };
        let closed = resource
            .with_value(|state| {
                state
                    .inner()
                    .closed
                    .load(std::sync::atomic::Ordering::Acquire)
            })
            .unwrap_or(true);
        if closed && let Some(state) = resource.take_for_retirement() {
            let revoked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if state.inner().stats.pending_output_bytes() != 0 {
                    crate::resource::PreparedSocketOutputClear::prepare(state.inner()).clear();
                }
            }));
            let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(state)));
            crate::resource::retain_output_incidents(revoked, retired);
        }
    }

    /// Whether this already closed source still owns accepted output bytes.
    #[doc(hidden)]
    #[must_use]
    pub fn output_flush_pending(&self) -> bool {
        match &self.resource {
            ClassicResource::Connected(resource) => resource
                .with_value(|state| {
                    let inner = state.inner();
                    inner.closed.load(std::sync::atomic::Ordering::Acquire)
                        && inner.stats.pending_output_bytes() != 0
                })
                .unwrap_or(false),
            _ => false,
        }
    }

    /// Prepare a weak provider locator for this already qualified live seat.
    /// The caller supplies the canonical port, not a resource-derived identity.
    #[must_use]
    pub fn downgrade(
        &self,
        port: dreamvm_term::Port,
        identity_domain: dreamvm_term::VmIdentityDomain,
    ) -> ClassicPortLocator {
        let resource = match &self.resource {
            ClassicResource::Listener(resource) => {
                WeakClassicResource::Listener(resource.downgrade())
            }
            ClassicResource::Connected(resource) => {
                WeakClassicResource::Connected(resource.downgrade())
            }
            ClassicResource::Datagram(resource) => {
                WeakClassicResource::Datagram(resource.downgrade())
            }
        };
        ClassicPortLocator {
            identity_domain,
            port,
            resource,
            membership: std::sync::Arc::clone(&self.membership),
        }
    }

    /// Resolve the exact typed backing of a freshly prepared resource.
    /// This does not establish port membership or accept an arbitrary VM route.
    #[must_use]
    pub fn from_resource_ref(
        reference: &ResourceRef,
        route: crate::ClassicBirthRegistry,
        port: dreamvm_term::Port,
        identity_domain: dreamvm_term::VmIdentityDomain,
        membership: std::sync::Arc<dyn dreamvm_resources::port_membership::SelectedPortMembership>,
        monitors: std::sync::Arc<crate::monitor::InetMonitorRegistry>,
        deliveries: std::sync::Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    ) -> Option<Self> {
        let resource = if let Ok(resource) = Resource::<SocketState>::from_resource_ref(reference) {
            ClassicResource::Connected(resource)
        } else if let Ok(resource) = Resource::<ListenerState>::from_resource_ref(reference) {
            ClassicResource::Listener(resource)
        } else {
            ClassicResource::Datagram(
                Resource::<UdpSocketState>::from_resource_ref(reference).ok()?,
            )
        };
        Some(Self {
            membership,
            route,
            port,
            identity_domain,
            resource,
            monitors,
            deliveries,
            name_override: std::sync::Mutex::new(None),
            peer_override: std::sync::Mutex::new(None),
        })
    }

    /// Active alias override for local sockname, if set via SETNAME.
    #[must_use]
    pub fn name_override(&self) -> Option<crate::resource::Endpoint> {
        self.name_override.lock().ok()?.clone()
    }

    /// Update the local sockname alias override.
    pub fn set_name_override(&self, endpoint: Option<crate::resource::Endpoint>) {
        if let Ok(mut guard) = self.name_override.lock() {
            *guard = endpoint;
        }
    }

    /// Active alias override for peername, if set via SETPEER.
    #[must_use]
    pub fn peer_override(&self) -> Option<crate::resource::Endpoint> {
        self.peer_override.lock().ok()?.clone()
    }

    /// Update the peername alias override.
    pub fn set_peer_override(&self, endpoint: Option<crate::resource::Endpoint>) {
        if let Ok(mut guard) = self.peer_override.lock() {
            *guard = endpoint;
        }
    }

    /// Whether this resource currently represents an established connected socket.
    ///
    /// # Panics
    ///
    /// Panics if the internal TCP role mutex is poisoned.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        match &self.resource {
            ClassicResource::Connected(socket) => socket
                .with_value(|state| {
                    let inner = state.inner();
                    !inner.closed.load(std::sync::atomic::Ordering::SeqCst)
                        && inner.socket_fd.has_descriptor()
                        && matches!(
                            *inner.role.lock().expect("TCP role mutex poisoned"),
                            crate::resource::TcpRole::Connected
                        )
                })
                .unwrap_or(false),
            ClassicResource::Datagram(socket) => socket
                .with_value(|state| !state.inner().is_closed() && state.connected_peer().is_some())
                .unwrap_or(false),
            ClassicResource::Listener(_) => false,
        }
    }

    /// Raw file descriptor owned by this classic resource, if open.
    #[must_use]
    pub fn control_raw_fd(&self) -> Option<std::os::fd::RawFd> {
        use std::os::fd::AsRawFd;
        use std::sync::atomic::Ordering;
        match &self.resource {
            ClassicResource::Connected(socket) => socket
                .with_value(|state| {
                    let inner = state.inner();
                    if inner.closed.load(Ordering::Acquire) {
                        None
                    } else {
                        inner.socket_fd.with_descriptor(|descriptor| {
                            (descriptor.0 >= 0).then_some(descriptor.0)
                        })
                    }
                })
                .ok()
                .flatten(),
            ClassicResource::Listener(listener) => listener
                .with_value(|state| state.clone_inner().kind().map(|kind| kind.as_raw_fd()))
                .ok()
                .flatten(),
            ClassicResource::Datagram(socket) => socket
                .with_value(|state| {
                    let inner = state.inner();
                    (!inner.is_closed()).then(|| inner.sock_handle.as_raw_fd())
                })
                .ok()
                .flatten(),
        }
    }

    /// Borrow the original callback and reader source from this same resource.
    /// Legacy modern or native resources do not have a classic port source.
    #[must_use]
    pub fn activity_source(&self) -> Option<dreamvm_resources::port_profile::PortActivitySource> {
        match &self.resource {
            ClassicResource::Listener(resource) => resource
                .with_value(|state| state.classic_activity().cloned())
                .ok()
                .flatten(),
            ClassicResource::Connected(resource) => resource
                .with_value(|state| state.classic_activity().cloned())
                .ok()
                .flatten(),
            ClassicResource::Datagram(resource) => resource
                .with_value(|state| state.classic_activity().cloned())
                .ok()
                .flatten(),
        }
    }

    /// Capture a weak target-connect permission while this original Live seat
    /// still lends its exact resource. No provider owner or graph is changed.
    #[doc(hidden)]
    #[must_use]
    pub fn prepare_target_connect(&self) -> Option<PreparedClassicTargetConnect> {
        let (resource, delivery_id) = match &self.resource {
            ClassicResource::Listener(resource) => {
                (WeakClassicResource::Listener(resource.downgrade()), None)
            }
            ClassicResource::Connected(resource) => (
                WeakClassicResource::Connected(resource.downgrade()),
                resource.with_value(SocketState::delivery_id).ok()?,
            ),
            ClassicResource::Datagram(resource) => (
                WeakClassicResource::Datagram(resource.downgrade()),
                resource.with_value(UdpSocketState::delivery_id).ok()?,
            ),
        };
        Some(PreparedClassicTargetConnect {
            resource,
            delivery_id,
            port: self.port.clone(),
            identity_domain: self.identity_domain.clone(),
            deliveries: std::sync::Arc::downgrade(&self.deliveries),
        })
    }

    /// Commit a bang connect under its original table graph without borrowing
    /// the proposed process. A local PID need not still have a resident.
    #[doc(hidden)]
    pub fn connect_bang_with_graph(
        &self,
        owner: &Pid,
        expected_owner: &Pid,
        graph_commit: impl FnOnce(&mut dyn FnMut() -> bool) -> bool,
    ) -> bool {
        let Some(source) = self.prepare_target_connect() else {
            return false;
        };
        source.commit_with_graph(&self.deliveries, owner, Some(expected_owner), graph_commit)
    }

    /// Observe the current owner from the same state changed by transfer.
    /// Closed or poisoned resources have no accessible owner.
    #[must_use]
    pub fn owner(&self) -> Option<Pid> {
        match &self.resource {
            ClassicResource::Listener(resource) => {
                resource.with_value(ListenerState::owner).ok().flatten()
            }
            ClassicResource::Connected(resource) => {
                resource.with_value(SocketState::owner).ok().flatten()
            }
            ClassicResource::Datagram(resource) => {
                resource.with_value(UdpSocketState::owner).ok().flatten()
            }
        }
    }

    /// Replace the current port owner and exact active-delivery destination.
    /// This does not pause, sweep, or rearm the reader.
    #[doc(hidden)]
    pub fn connect_owner(&self, owner: &Pid) -> bool {
        if owner.local_parts(&self.identity_domain).is_none() {
            return false;
        }
        match &self.resource {
            ClassicResource::Listener(resource) => resource
                .with_value(|state| {
                    state.set_owner(owner.clone());
                })
                .is_ok(),
            ClassicResource::Connected(resource) => {
                let Ok(id) = resource.with_value(SocketState::delivery_id) else {
                    return false;
                };
                let update = || {
                    resource
                        .with_value(|state| state.set_owner(owner.clone()))
                        .is_ok()
                };
                match id {
                    Some(id) => self.deliveries.connect_owner_with_provider(
                        id,
                        &self.port,
                        owner.clone(),
                        update,
                    ),
                    None => update(),
                }
            }
            ClassicResource::Datagram(resource) => {
                let Ok(id) = resource.with_value(UdpSocketState::delivery_id) else {
                    return false;
                };
                let update = || {
                    resource
                        .with_value(|state| state.set_owner(owner.clone()))
                        .is_ok()
                };
                match id {
                    Some(id) => self.deliveries.connect_owner_with_provider(
                        id,
                        &self.port,
                        owner.clone(),
                        update,
                    ),
                    None => update(),
                }
            }
        }
    }

    /// Observe the driver name and current mode from the canonical resource.
    /// Closed or poisoned resources have no accessible metadata.
    #[must_use]
    pub fn driver_metadata(&self) -> Option<(&'static str, bool)> {
        match &self.resource {
            ClassicResource::Listener(resource) => resource
                .with_value(|state| ("tcp_inet", state.soft_opts().binary_mode != 0))
                .ok(),
            ClassicResource::Connected(resource) => resource
                .with_value(|state| ("tcp_inet", state.soft_opts().binary_mode != 0))
                .ok(),
            ClassicResource::Datagram(resource) => resource
                .with_value(|state| ("udp_inet", state.binary_mode()))
                .ok(),
        }
    }

    pub(crate) fn control_deliveries(
        &self,
    ) -> std::sync::Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry> {
        std::sync::Arc::clone(&self.deliveries)
    }
    pub(crate) fn control_port(&self) -> &dreamvm_term::Port {
        &self.port
    }
    // INET_F_ACTIVE denotes an established TCP connection, not active
    // message delivery. These original allocations exist only after their
    // bind/listen/connect birth has completed (inet_drv.c INET_STATE_*).
    pub(crate) fn control_descriptor_status(&self) -> Option<u32> {
        match &self.resource {
            ClassicResource::Listener(resource) => resource
                .with_value(|state| state.clone_inner().descriptor_status())
                .ok(),
            ClassicResource::Connected(resource) => resource
                .with_value(|state| {
                    if state
                        .inner()
                        .closed
                        .load(std::sync::atomic::Ordering::SeqCst)
                        || !state.inner().socket_fd.has_descriptor()
                    {
                        0
                    } else {
                        let mut status =
                            match *state.inner().role.lock().expect("TCP role mutex poisoned") {
                                crate::resource::TcpRole::Open => 1,
                                crate::resource::TcpRole::Listening => 1 | 8,
                                crate::resource::TcpRole::Accepting => 1 | 8 | 32,
                                crate::resource::TcpRole::MultiAccepting => 1 | 8 | 32 | 256,
                                crate::resource::TcpRole::Connecting => 1 | 16,
                                crate::resource::TcpRole::Connected => 1 | 4,
                            };
                        if state
                            .inner()
                            .stats
                            .history
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .status_busy
                        {
                            status |= 0x0080;
                        }
                        status
                    }
                })
                .ok(),
            ClassicResource::Datagram(resource) => resource
                .with_value(|state| {
                    if state.inner().is_closed() {
                        0
                    } else if state.connected_peer().is_some() {
                        1 | 4
                    } else {
                        1
                    }
                })
                .ok(),
        }
    }

    pub(crate) fn control_active_mode(
        &self,
    ) -> Option<dreamvm_resources::socket_delivery::ActiveMode> {
        use dreamvm_resources::socket_delivery::ActiveMode;
        match &self.resource {
            ClassicResource::Listener(resource) => {
                resource.with_value(|state| state.listen_active()).ok()
            }
            ClassicResource::Connected(resource) => resource
                .with_value(|state| state.active_mode_with(|id| self.deliveries.active_mode(id)))
                .ok(),
            ClassicResource::Datagram(resource) => resource
                .with_value(|state| {
                    state
                        .delivery_id()
                        .and_then(|id| self.deliveries.active_mode(id))
                        .unwrap_or(ActiveMode::Passive)
                })
                .ok(),
        }
    }

    // Only canonical Home consumers may borrow this already qualified owner.
    // Resource-facing calls retain their original route and TLS qualification.
    pub(crate) fn original_resource(&self) -> &ClassicResource {
        &self.resource
    }

    /// Borrow a source handle to the same allocation, without copying state.
    #[must_use]
    pub fn as_resource_ref(&self) -> ResourceRef {
        match &self.resource {
            ClassicResource::Listener(resource) => resource.as_resource_ref(),
            ClassicResource::Connected(resource) => resource.as_resource_ref(),
            ClassicResource::Datagram(resource) => resource.as_resource_ref(),
        }
    }
    /// Close the same host backing, then notify through its captured VM routes.
    /// The resource allocation remains owned for later guard-free retirement.
    /// `original_reason` determines queue discard; `reason` retains the exact
    /// visible value for socket-monitor notification after any kill rewrite.
    ///
    /// # Errors
    /// Returns the first contained incident after attempting every close phase.
    pub fn close_with_reason(
        &self,
        reason: &dreamvm_term::OwnedTerm,
        original_reason: &dreamvm_term::OwnedTerm,
    ) -> std::thread::Result<()> {
        let force_discard = original_reason
            .as_portable_atom()
            .is_some_and(|atom| atom.as_str() == "kill");
        let mut incident = None;
        let mut contain = |action: &mut dyn FnMut()| {
            if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(action)) {
                if incident.is_none() {
                    incident = Some(payload);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(payload)))
                {
                    std::mem::forget(secondary);
                }
            }
        };
        // Remove the derived lookup before callbacks, using the original
        // admitted domain even when teardown has sealed live qualification.
        let mut removed = None;
        contain(&mut || {
            removed = match &self.route {
                crate::ClassicBirthRegistry::Tcp(route) => {
                    route.remove_classic_locator(&self.port, &self.identity_domain)
                }
                crate::ClassicBirthRegistry::Udp(route) => {
                    route.remove_classic_locator(&self.port, &self.identity_domain)
                }
            };
        });
        match &self.resource {
            ClassicResource::Connected(resource) => {
                if let Ok((inner, delivery)) =
                    resource.with_value(|state| (state.clone_inner(), state.delivery_id()))
                {
                    if let Some(id) = delivery {
                        contain(&mut || self.deliveries.deregister(id));
                    }
                    contain(&mut || crate::resource::socket_close_classic(&inner, force_discard));
                }
            }
            ClassicResource::Listener(resource) => {
                if let Ok(inner) = resource.with_value(ListenerState::clone_inner) {
                    contain(&mut || crate::resource::listener_close(&inner));
                }
            }
            ClassicResource::Datagram(resource) => {
                if let Ok((inner, delivery)) =
                    resource.with_value(|state| (state.clone_inner(), state.delivery_id()))
                {
                    if let Some(id) = delivery {
                        contain(&mut || self.deliveries.deregister(id));
                    }
                    contain(&mut || crate::udp::udp_socket_close(&inner));
                }
            }
        }
        let reference = self.as_resource_ref();
        // ResourceRef::close drops the value, not just its public admission.
        // Keep this same value until the original accepted output drains.
        if !self.output_flush_pending() {
            contain(&mut || crate::tcp::mark_closed(&reference));
        }
        contain(&mut || {
            crate::tcp::notify_retained_socket_down(
                &self.monitors,
                reference.as_ptr() as usize,
                reason,
            )
        });
        contain(&mut || drop(removed.take()));
        match incident {
            Some(incident) => Err(incident),
            None => Ok(()),
        }
    }
}

/// Resolve only the current VM's derived weak locator. The canonical table
/// remains the resource owner; this retained handle authorizes no membership.
pub(crate) fn current_classic_resource(port: &dreamvm_term::Port) -> Option<ResourceRef> {
    crate::tcp::snapshot_current_tcp_registry()
        .and_then(|registry| registry.classic_resource(port))
        .or_else(|| {
            crate::udp::snapshot_current_udp_registry()
                .and_then(|registry| registry.classic_resource(port))
        })
}

/// Original socket input retained through provider qualification.
#[doc(hidden)]
pub enum SelectedSocketInput {
    /// One current-VM socket backing and its unchanged published identity.
    Live {
        /// Retained original backing, without a descriptor or state copy.
        resource: ResourceRef,
        /// Exact canonical Port or existing native Resource identity.
        identity: dreamvm_resources::socket_delivery::SocketIdentity,
    },
    /// The original Port remains available for the called wrapper's error law.
    ClosedPort(dreamvm_term::Port),
    /// No classic locator resolved. The canonical family observer must decide
    /// live linked-driver dispatch versus the called wrapper's closed law.
    UnresolvedPort(dreamvm_term::Port),
}

pub(crate) fn selected_socket_input(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<Option<SelectedSocketInput>, dreamvm_term::RegionSetTermProjectionRejection> {
    if let Some(port) = value.as_port()? {
        return Ok(Some(match current_classic_resource(&port) {
            Some(resource) => SelectedSocketInput::Live {
                resource,
                identity: dreamvm_resources::socket_delivery::SocketIdentity::Port(port),
            },
            None => match current_classic_port_is_live(&port) {
                Some(false) => SelectedSocketInput::ClosedPort(port),
                Some(true) | None => SelectedSocketInput::UnresolvedPort(port),
            },
        }));
    }
    Ok(value
        .retain_resource()?
        .map(|resource| SelectedSocketInput::Live {
            identity: dreamvm_resources::socket_delivery::SocketIdentity::Resource(
                resource.clone(),
            ),
            resource,
        }))
}

/// Resolve a retained lexical socket role through its same current VM route.
/// The role stays occupied through retry and terminal publication.
pub(crate) fn yielding_socket_resource(
    context: &mut dreamvm_error::YieldingResumeContext<'_>,
    root: dreamvm_error::YieldingRootId,
) -> Result<Option<ResourceRef>, dreamvm_error::YieldingResumeFailure> {
    if context.etf_term_class(root)? == dreamvm_term::LexicalTermClass::Port {
        return match context.etf_identity(root)? {
            Some(dreamvm_error::YieldingEtfIdentity::Port(port)) => {
                Ok(current_classic_resource(&port))
            }
            _ => Err(dreamvm_error::YieldingResumeFailure::BackendInvariant),
        };
    }
    context.resource_ref(root)
}

/// Recover the original published identity from the same admitted backing.
/// Native and modern resources retain their original Resource identity.
pub(crate) fn socket_identity(
    resource: &ResourceRef,
) -> dreamvm_resources::socket_delivery::SocketIdentity {
    let port = Resource::<SocketState>::from_resource_ref(resource)
        .ok()
        .and_then(|state| {
            state
                .with_value(|state| state.classic_activity().map(|source| source.port().clone()))
                .ok()
                .flatten()
        })
        .or_else(|| {
            Resource::<ListenerState>::from_resource_ref(resource)
                .ok()
                .and_then(|state| {
                    state
                        .with_value(|state| {
                            state.classic_activity().map(|source| source.port().clone())
                        })
                        .ok()
                        .flatten()
                })
        })
        .or_else(|| {
            Resource::<UdpSocketState>::from_resource_ref(resource)
                .ok()
                .and_then(|state| {
                    state
                        .with_value(|state| {
                            state.classic_activity().map(|source| source.port().clone())
                        })
                        .ok()
                        .flatten()
                })
        });
    match port {
        Some(port) => dreamvm_resources::socket_delivery::SocketIdentity::Port(port),
        None => dreamvm_resources::socket_delivery::SocketIdentity::Resource(resource.clone()),
    }
}

/// Project one socket operand in the currently installed provider VM.
/// Resource callers retain their original API. Port lookup retains the exact
/// original identity on a miss, so consumers can preserve wrapper error order.
///
/// # Errors
/// Returns the lexical projection refusal without consuming the source role.
#[doc(hidden)]
pub fn project_selected_classic_socket(
    value: dreamvm_bif_traits::TermRef<'_>,
) -> Result<Option<SelectedSocketInput>, dreamvm_term::RegionSetTermProjectionRejection> {
    selected_socket_input(value)
}

/// Read the original canonical live index, never infer death from weak absence.
fn current_classic_port_is_live(port: &dreamvm_term::Port) -> Option<bool> {
    crate::tcp::snapshot_current_tcp_registry()
        .and_then(|registry| registry.classic_port_is_live(port))
        .or_else(|| {
            crate::udp::snapshot_current_udp_registry()
                .and_then(|registry| registry.classic_port_is_live(port))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct LiveIndexInput;
    impl dreamvm_resources::port_membership::SelectedPortMembership for LiveIndexInput {
        fn is_live(&self, id: u64) -> bool {
            id == 1
        }
        fn linked_ports(&self, _: &Pid) -> Result<Vec<dreamvm_term::Port>, ()> {
            Ok(Vec::new())
        }
    }

    #[test]
    fn original_datagram_getopts_preserves_multicast_value_family_and_next_mode() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .build()
            .unwrap();
        let _entered = runtime.enter();
        for ipv6 in [false, true] {
            let domain = dreamvm_term::VmIdentityDomain::new();
            let _identity = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
            let port = domain.mint_port(1).unwrap();
            let descriptor =
                std::net::UdpSocket::bind(if ipv6 { "[::1]:0" } else { "127.0.0.1:0" }).unwrap();
            let socket = socket2::SockRef::from(&descriptor);
            if ipv6 {
                socket.set_multicast_if_v6(0).unwrap();
            } else {
                socket
                    .set_multicast_if_v4(&std::net::Ipv4Addr::LOCALHOST)
                    .unwrap();
            }
            descriptor.set_nonblocking(true).unwrap();
            let resource = Resource::new_unregistered(UdpSocketState::with_mode(
                crate::resource::DatagramSocket::Inet(
                    tokio::net::UdpSocket::from_std(descriptor).unwrap(),
                ),
                None,
                true,
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            ));
            let canonical = ClassicPortResource::from_resource_ref(
                &resource.as_resource_ref(),
                crate::ClassicBirthRegistry::Udp(Arc::new(crate::udp::UdpRegistry::new())),
                port,
                domain.clone(),
                Arc::new(LiveIndexInput),
                Arc::new(crate::InetMonitorRegistry::new_in_domain(domain.clone())),
                Arc::new(dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(domain)),
            )
            .unwrap();
            let reply = crate::inet_getopts::classic_control_getopts(
                &canonical,
                &[11, 24],
                dreamvm_resources::socket_delivery::ActiveMode::Passive,
            )
            .unwrap();
            let expected = if ipv6 {
                vec![1, 11, 0, 0, 0, 0, 0, 0, 0, 2, 24, 0, 0, 0, 1]
            } else {
                vec![1, 11, 127, 0, 0, 1, 0, 0, 0, 1, 24, 0, 0, 0, 1]
            };
            assert_eq!(reply, expected);
        }
    }

    #[test]
    fn canonical_close_removes_weak_lookup_while_backing_survives_vm_sealing() {
        let runtime = tokio::runtime::Runtime::new().expect("socket runtime");
        let _entered = runtime.enter();
        let domain = dreamvm_term::VmIdentityDomain::new();
        let identity_owner = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        let port = domain.mint_port(1).expect("original port");
        let owner = domain.mint_pid(1, 0).expect("original owner");
        let route = Arc::new(crate::tcp::TcpRegistry::new());
        route
            .prepare_classic_locator(port.clone(), &domain)
            .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        let source = dreamvm_resources::port_profile::PortActivitySource::new(
            port.clone(),
            dreamvm_resources::port_profile::PortProfileJournal::new(Arc::new(
                tokio::sync::Notify::new(),
            )),
        );
        let resource = Resource::new_unregistered(
            ListenerState::new(
                crate::resource::ListenerKind::Tcp(Arc::new(listener)),
                crate::resource::Endpoint::Inet(address),
                Some(owner.clone()),
                crate::resource::SoftOpts::default(),
                Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
            )
            .with_classic_activity(source),
        );
        let external = resource.as_resource_ref();
        let canonical = ClassicPortResource::from_resource_ref(
            &external,
            crate::ClassicBirthRegistry::Tcp(Arc::clone(&route)),
            port.clone(),
            domain.clone(),
            Arc::new(LiveIndexInput),
            Arc::new(crate::InetMonitorRegistry::new_in_domain(domain.clone())),
            Arc::new(
                dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(domain.clone()),
            ),
        )
        .expect("same canonical resource");
        let locator = canonical.downgrade(port.clone(), domain.clone());
        route
            .with_prepared_classic_locator_publication(&port, &domain, |credit| {
                credit.commit(locator)
            })
            .unwrap();
        assert!(route.classic_resource(&port).unwrap().ptr_eq(&external));
        // No process registry contains this minted PID. OTP's bang branch
        // nevertheless accepts it without attempting a target link.
        let absent = domain.mint_pid(99, 0).expect("valid absent local PID");
        assert!(canonical.connect_bang_with_graph(&absent, &owner, |update| update()));
        assert_eq!(canonical.owner(), Some(absent.clone()));
        assert!(!canonical.connect_bang_with_graph(&owner, &owner, |update| update()));
        assert_eq!(canonical.owner(), Some(absent));
        let foreign = dreamvm_term::VmIdentityDomain::new();
        let foreign_port = foreign.mint_port(1).unwrap();
        assert_eq!(port, foreign_port);
        drop(identity_owner);
        assert!(
            route
                .remove_classic_locator(&foreign_port, &foreign)
                .is_none()
        );
        let normal = dreamvm_term::OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));
        canonical.close_with_reason(&normal, &normal).unwrap();
        assert!(route.remove_classic_locator(&port, &domain).is_none());
        assert!(resource.with_value(ListenerState::owner).is_err());
        assert!(canonical.as_resource_ref().ptr_eq(&external));
    }
}
