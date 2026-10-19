//! Original canonical classic socket birth and prepared provider publication.

use dreamvm_bif_traits::{BifArgs, ExceptionSpec};
use dreamvm_resources::{
    Resource, io_accounting::IoAccounting, socket_delivery::SocketDeliveryRegistry,
};
use dreamvm_term::{Pid, Port, ResourceRef};
use std::sync::Arc;

/// The backend selected by the loaded OTP classic TCP wrapper.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClassicTcpFamily {
    /// IPv4 `inet_tcp` backend.
    Inet,
    /// IPv6 `inet6_tcp` backend.
    Inet6,
    /// Unix-domain `local_tcp` backend.
    Local,
}

impl ClassicTcpFamily {
    /// The module `inet_db` records for an accepted classic socket.
    #[must_use]
    pub const fn backend_module(self) -> &'static str {
        match self {
            Self::Inet => "inet_tcp",
            Self::Inet6 => "inet6_tcp",
            Self::Local => "local_tcp",
        }
    }
}

/// Exact caller and VM host routes captured before admitting socket birth.
#[doc(hidden)]
pub struct ClassicBirthContext {
    pub(crate) owner: Option<Pid>,
    pub(crate) tcp_callback: Arc<crate::ClassicTcpCallback>,
    pub(crate) activity: Option<dreamvm_resources::port_profile::PortActivitySource>,
    pub(crate) identity: Option<dreamvm_resources::socket_delivery::SocketIdentity>,
    pub(crate) accounting: Arc<IoAccounting>,
    pub(crate) deliveries: Arc<SocketDeliveryRegistry>,
    pub(crate) handle: tokio::runtime::Handle,
}
impl ClassicBirthContext {
    /// Capture the already installed caller's resource routes without host effects.
    ///
    /// # Errors
    /// Returns the existing selected provider validation or host-context failure.
    pub fn capture() -> Result<Self, ExceptionSpec> {
        let handle = tokio::runtime::Handle::try_current().map_err(|_| ExceptionSpec::NoRuntime)?;
        Ok(Self {
            owner: dreamvm_resources::async_bif::owning_pid_attribution(),
            tcp_callback: crate::ClassicTcpCallback::new(),
            identity: None,
            activity: None,
            accounting: dreamvm_resources::io_accounting::current_or_standalone(),
            deliveries: dreamvm_resources::socket_delivery::current_or_fallback(),
            handle,
        })
    }
    /// Capture an existing linked descriptor's original Home routes.
    /// The caller qualifies the same live Port and controlling owner first.
    #[doc(hidden)]
    pub fn for_linked_port(
        owner: Pid,
        port: Port,
        activity: dreamvm_resources::port_profile::PortActivitySource,
        accounting: Arc<IoAccounting>,
        deliveries: Arc<SocketDeliveryRegistry>,
        handle: tokio::runtime::Handle,
    ) -> Self {
        Self {
            owner: Some(owner),
            tcp_callback: crate::ClassicTcpCallback::new(),
            identity: Some(dreamvm_resources::socket_delivery::SocketIdentity::Port(
                port,
            )),
            activity: Some(activity),
            accounting,
            deliveries,
            handle,
        }
    }

    /// Borrow the original runtime which owns the admitted host operation.
    #[must_use]
    pub fn runtime_handle(&self) -> &tokio::runtime::Handle {
        &self.handle
    }

    /// Borrow the caller captured by the original host birth plan.
    /// This observation supplies no process lifecycle or publication authority.
    #[doc(hidden)]
    #[must_use]
    pub fn owner(&self) -> Option<&Pid> {
        self.owner.as_ref()
    }

    /// Borrow the exact delivery route used by this birth and its later reader.
    #[must_use]
    pub fn deliveries(&self) -> &Arc<SocketDeliveryRegistry> {
        &self.deliveries
    }
}

/// Source-free semantic failure of a parsed classic birth.
#[doc(hidden)]
#[derive(Debug)]
pub enum ClassicBirthFailure {
    Error(erly_symbols::Atom),
    Raise(ExceptionSpec),
}

/// Refusal before reserving derived classic lookup capacity.
#[doc(hidden)]
#[derive(Debug)]
pub enum ClassicLocatorAdmissionFailure {
    /// The existing weak index cannot reserve its original empty row.
    Allocation,
    /// The port is not local to the admitted VM domain.
    ForeignIdentity,
    /// The exact identity already has a derived lookup row.
    Occupied,
}

/// Original existing provider route captured before any socket host effect.
/// This route owns only derived weak lookup entries, not socket lifetime.
#[doc(hidden)]
#[derive(Clone)]
pub enum ClassicBirthRegistry {
    Tcp(Arc<crate::tcp::TcpRegistry>),
    Udp(Arc<crate::udp::UdpRegistry>),
}

/// Borrowed publication credit for the original admitted empty weak row.
/// Its registry lock and exact qualification precede the lifecycle loan.
#[doc(hidden)]
#[must_use = "a prepared weak row credit must commit or remain unchanged"]
pub struct PreparedClassicLocatorPublication<'slot> {
    slot: &'slot mut Option<crate::ClassicPortLocator>,
}
impl<'slot> PreparedClassicLocatorPublication<'slot> {
    pub(crate) fn new(slot: &'slot mut Option<crate::ClassicPortLocator>) -> Self {
        debug_assert!(slot.is_none());
        Self { slot }
    }
    /// Publish the original staged admission's already-qualified weak locator.
    /// The exclusive empty slot requires no lock, lookup, allocation or drop.
    /// The caller qualifies the locator before entering its lifecycle loan.
    pub fn commit(self, locator: crate::ClassicPortLocator) {
        *self.slot = Some(locator);
    }
}

impl ClassicBirthRegistry {
    /// Lend the exact empty weak row after acquiring its original registry lock.
    /// The callback may enter the lifecycle loan; commit itself is scalar.
    ///
    /// # Errors
    /// Returns a typed stale, foreign or occupied row refusal before callback.
    ///
    /// # Panics
    /// Panics on a poisoned framework registry or if the callback panics.
    pub fn with_prepared_classic_locator_publication<R>(
        &self,
        port: &Port,
        domain: &dreamvm_term::VmIdentityDomain,
        publish: impl FnOnce(PreparedClassicLocatorPublication<'_>) -> R,
    ) -> Result<R, ClassicLocatorAdmissionFailure> {
        match self {
            Self::Tcp(registry) => {
                registry.with_prepared_classic_locator_publication(port, domain, publish)
            }
            Self::Udp(registry) => {
                registry.with_prepared_classic_locator_publication(port, domain, publish)
            }
        }
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "the dormant birth plan retains its original source without a new allocation"
)]
enum BirthPlan {
    Tcp(crate::tcp::ClassicTcpBirthPlan),
    Udp(crate::udp::ClassicUdpBirthPlan),
}
/// Parsed dormant host operation. No socket is opened until `complete` is polled.
#[doc(hidden)]
pub struct ClassicBirthPlan {
    plan: BirthPlan,
    registry: ClassicBirthRegistry,
    context: ClassicBirthContext,
    backend_override: Option<ClassicTcpFamily>,
}

/// Original raw ACCEPT arguments and routes retained by its Port bank.
/// Input readiness and deadlines belong to that bank, not to this request.
#[doc(hidden)]
pub struct ClassicTcpAcceptRequest {
    listener: Resource<crate::resource::SocketState>,
    context: ClassicBirthContext,
    registry: ClassicBirthRegistry,
    timeout: Option<u64>,
    family: ClassicTcpFamily,
}

impl ClassicTcpAcceptRequest {
    pub(crate) fn prepare(
        listener: Resource<crate::resource::SocketState>,
        timeout: Option<u64>,
        context: ClassicBirthContext,
        registry: Arc<crate::TcpRegistry>,
        family: ClassicTcpFamily,
    ) -> Self {
        Self {
            listener,
            context,
            registry: ClassicBirthRegistry::Tcp(registry),
            timeout,
            family,
        }
    }

    /// Borrow the exact original caller and host routes before admission.
    #[must_use]
    pub fn context(&self) -> &ClassicBirthContext {
        &self.context
    }

    /// Borrow the original weak publication route for the unpublished child.
    #[must_use]
    pub fn registry(&self) -> &ClassicBirthRegistry {
        &self.registry
    }

    /// Move the request's deadline into its original operation record.
    #[must_use]
    pub fn take_timeout(&mut self) -> Option<u64> {
        self.timeout.take()
    }

    /// Prepare the same read-half lender for the original current-role bank.
    ///
    /// # Errors
    /// Returns the original backing or allocation refusal before host input.
    pub fn prepare_input(&self) -> Result<crate::ClassicTcpInput, ClassicBirthFailure> {
        crate::ClassicTcpInput::prepare(self.listener.clone(), self.context.handle.clone())
    }

    /// Build the original accepted child after current-role input succeeds.
    /// Current parent soft options are read at this successful input boundary.
    ///
    /// # Errors
    /// Returns the existing post-accept backing preparation error.
    ///
    /// # Panics
    /// Panics if an internal TCP request has lost its original TCP registry.
    pub fn complete(
        self,
        socket: socket2::Socket,
        port: Port,
        activity: dreamvm_resources::port_profile::PortActivitySource,
    ) -> Result<PreparedClassicBirth, ClassicBirthFailure> {
        let (soft, linger_zero) = self
            .listener
            .with_value(|state| (state.soft_opts(), state.inner().tcp_callback.linger_zero()))
            .map_err(|_| ClassicBirthFailure::Error(erly_symbols::Atom::known("closed")))?;
        let mut context = self.context;
        context.tcp_callback.set_linger_zero(linger_zero);
        context.identity = Some(dreamvm_resources::socket_delivery::SocketIdentity::Port(
            port,
        ));
        context.activity = Some(activity);
        let ClassicBirthRegistry::Tcp(registry) = self.registry else {
            unreachable!("an original TCP ACCEPT retains its TCP registry");
        };
        let descriptor =
            crate::socket_descriptor::ClassicSocket::owned(socket).map_err(|error| {
                ClassicBirthFailure::Error(crate::classic_error::classic_error_atom(&error))
            })?;
        let mut prepared = PreparedClassicBirth::linked_stream(
            crate::resource::AcceptedStream::External(descriptor),
            context,
            registry,
            soft,
            dreamvm_resources::socket_delivery::ActiveMode::Passive,
            crate::resource::TcpRole::Connected,
        )?;
        prepared.backend_override = Some(self.family);
        Ok(prepared)
    }
}

enum PreparedBirth {
    Tcp(crate::tcp::ClassicTcpBirthReady),
    Udp(crate::udp::ClassicUdpBirthReady),
}
/// Unpublished exact socket allocation and its dormant reader activation.
/// Retain this owner until canonical Port and caller-result publication succeed.
#[doc(hidden)]
pub struct PreparedClassicBirth {
    prepared: PreparedBirth,
    backend_override: Option<ClassicTcpFamily>,
}
impl std::fmt::Debug for PreparedClassicBirth {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedClassicBirth")
            .finish_non_exhaustive()
    }
}

impl PreparedClassicBirth {
    pub(crate) fn linked_stream(
        io: crate::resource::AcceptedStream,
        context: ClassicBirthContext,
        registry: Arc<crate::tcp::TcpRegistry>,
        soft: crate::resource::SoftOpts,
        active: dreamvm_resources::socket_delivery::ActiveMode,
        role: crate::resource::TcpRole,
    ) -> Result<Self, ClassicBirthFailure> {
        let ready = crate::tcp::prepare_linked_stream(io, context, registry, soft, active, role)?;
        Ok(Self {
            prepared: PreparedBirth::Tcp(ready),
            backend_override: None,
        })
    }

    pub(crate) fn linked_datagram(
        io: crate::resource::DatagramSocket,
        context: ClassicBirthContext,
        soft: crate::resource::SoftOpts,
        active: dreamvm_resources::socket_delivery::ActiveMode,
    ) -> Result<Self, ClassicBirthFailure> {
        let ready = crate::udp::ClassicUdpBirthReady::from_linked(io, context, soft, active)?;
        Ok(Self {
            prepared: PreparedBirth::Udp(ready),
            backend_override: None,
        })
    }

    /// The direct accept callee's backend, consumed by the canonical Port datum.
    #[must_use]
    pub fn backend_override(&self) -> Option<ClassicTcpFamily> {
        self.backend_override
    }
    /// Borrow the original TCP host runtime before canonical input admission.
    #[doc(hidden)]
    pub fn tcp_runtime(&self) -> Option<&tokio::runtime::Handle> {
        match &self.prepared {
            PreparedBirth::Tcp(ready) => ready.runtime(),
            PreparedBirth::Udp(_) => None,
        }
    }

    /// Borrow the same allocation that the canonical port seat will retain.
    ///
    /// # Panics
    /// Panics if an internal successful TCP completion contains a failure.
    #[must_use]
    pub fn resource(&self) -> &ResourceRef {
        match &self.prepared {
            PreparedBirth::Tcp(value) => {
                value.resource().expect("prepared TCP birth is a resource")
            }
            PreparedBirth::Udp(value) => value.resource(),
        }
    }
    /// Start the existing reader and passive notice after publication.
    /// This may allocate or spawn. Call it outside heap, port and lifecycle loans.
    /// Cancellation before this step drops only the unpublished candidate.
    pub fn activate(self) {
        match self.prepared {
            PreparedBirth::Tcp(value) => value.activate(),
            PreparedBirth::Udp(value) => value.activate(),
        }
    }
}
impl ClassicBirthPlan {
    /// Parse the selected classic TCP backend before reserving a descriptor.
    /// `family` preserves the backend selected by the original OTP wrapper.
    ///
    /// # Errors
    /// Returns the existing selected provider validation or host-context failure.
    pub fn tcp_listen(args: BifArgs<'_>, family: ClassicTcpFamily) -> Result<Self, ExceptionSpec> {
        let plan = crate::tcp::classic_tcp_listen_plan(args, family)?;
        let context = ClassicBirthContext::capture()?;
        Ok(Self {
            plan: BirthPlan::Tcp(plan),
            registry: ClassicBirthRegistry::Tcp(crate::tcp::current_or_standalone_tcp_registry()),
            context,
            backend_override: None,
        })
    }
    /// Parse `gen_tcp:connect/3,4`, preserving the existing sockaddr-map branch.
    /// `None` retains the ordinary module-backend dispatch disposition.
    ///
    /// # Errors
    /// Returns the existing selected provider validation or host-context failure.
    pub fn tcp_connect(
        args: BifArgs<'_>,
        arity: usize,
        family: ClassicTcpFamily,
    ) -> Result<Option<Self>, ExceptionSpec> {
        let Some((plan, context)) = crate::tcp::classic_tcp_connect_plan(args, arity, family)?
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            plan: BirthPlan::Tcp(plan),
            registry: ClassicBirthRegistry::Tcp(crate::tcp::current_or_standalone_tcp_registry()),
            context,
            backend_override: None,
        }))
    }
    /// Parse `gen_udp` or `inet_udp` open arguments without opening the socket.
    ///
    /// # Errors
    /// Returns the existing selected provider validation or host-context failure.
    pub fn udp_open(
        args: BifArgs<'_>,
        arity: usize,
        boot_probe: bool,
    ) -> Result<Self, ClassicBirthFailure> {
        let plan = crate::udp::classic_udp_open_plan(args, arity, boot_probe)
            .map_err(ClassicBirthFailure::Raise)?;
        let context = ClassicBirthContext::capture().map_err(|failure| {
            if boot_probe {
                ClassicBirthFailure::Error(crate::atoms::atom_eafnosupport())
            } else {
                ClassicBirthFailure::Raise(failure)
            }
        })?;
        Ok(Self {
            plan: BirthPlan::Udp(plan),
            registry: ClassicBirthRegistry::Udp(crate::udp::current_or_standalone_udp_registry()),
            context,
            backend_override: None,
        })
    }
    /// Retain the original weak lookup route before admitting its empty row.
    /// Cancellation and close use this same route, never later thread context.
    #[must_use]
    pub fn registry(&self) -> &ClassicBirthRegistry {
        &self.registry
    }

    /// Borrow captured routes for the canonical pending seat admission.
    #[must_use]
    pub fn context(&self) -> &ClassicBirthContext {
        &self.context
    }
    /// Perform the host operation after port and lifecycle admission.
    /// The exact admitted Port identity enters delivery custody before any host
    /// effect. Poll in the original installed runtime context. The future owns
    /// no port seat or result words and inserts no strong provider registry row.
    pub fn start(
        mut self,
        port: Port,
        activity: dreamvm_resources::port_profile::PortActivitySource,
    ) -> impl std::future::Future<Output = Result<PreparedClassicBirth, ClassicBirthFailure>> + Send
    {
        self.context.identity = Some(dreamvm_resources::socket_delivery::SocketIdentity::Port(
            port,
        ));
        self.context.activity = Some(activity);
        self.complete()
    }

    async fn complete(self) -> Result<PreparedClassicBirth, ClassicBirthFailure> {
        let prepared = match self.plan {
            BirthPlan::Tcp(plan) => {
                let ClassicBirthRegistry::Tcp(registry) = self.registry else {
                    unreachable!("an original TCP birth retains its TCP registry");
                };
                PreparedBirth::Tcp(plan.complete(self.context, registry).await.into_result()?)
            }
            BirthPlan::Udp(plan) => PreparedBirth::Udp(plan.complete(self.context)?),
        };
        Ok(PreparedClassicBirth {
            prepared,
            backend_override: self.backend_override,
        })
    }
}

#[cfg(test)]
mod input_refusal_tests {
    use super::*;

    #[tokio::test]
    async fn closed_accept_source_is_not_an_allocation_refusal() {
        let listener =
            socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
        listener
            .bind(
                &"127.0.0.1:0"
                    .parse::<std::net::SocketAddr>()
                    .unwrap()
                    .into(),
            )
            .unwrap();
        listener.listen(1).unwrap();
        let descriptor = crate::socket_descriptor::ClassicSocket::owned(listener).unwrap();
        let accounting = Arc::new(IoAccounting::new());
        let state = crate::resource::SocketState::new_with_role(
            crate::resource::AcceptedStream::External(descriptor),
            None,
            accounting.clone(),
            crate::TcpRole::Listening,
        )
        .unwrap();
        let source = Resource::new_unregistered(state);
        let context = ClassicBirthContext {
            tcp_callback: crate::ClassicTcpCallback::new(),
            owner: None,
            activity: None,
            identity: None,
            accounting,
            deliveries: Arc::new(SocketDeliveryRegistry::new(
                dreamvm_term::VmIdentityDomain::new(),
            )),
            handle: tokio::runtime::Handle::current(),
        };
        let request = ClassicTcpAcceptRequest::prepare(
            source.clone(),
            None,
            context,
            Arc::new(crate::TcpRegistry::new()),
            ClassicTcpFamily::Inet,
        );
        source.close();
        assert!(
            matches!(request.prepare_input(), Err(ClassicBirthFailure::Error(reason))
            if reason.as_str() == "closed")
        );
    }
}
