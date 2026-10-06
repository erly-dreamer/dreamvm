//! Same-resource classic socket ownership for the canonical port table.

use crate::resource::{ListenerState, SocketState};
use crate::udp::UdpSocketState;
use dreamvm_resources::{Resource, WeakResource};
use dreamvm_term::{Pid, ResourceRef};

/// Typed strong owner for a canonical classic port's existing socket resource.
/// No socket state is copied and no provider registry is consulted.
#[doc(hidden)]
enum ClassicResource {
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
    monitors: std::sync::Arc<crate::monitor::InetMonitorRegistry>,
    deliveries: std::sync::Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
}

#[derive(Clone)]
enum WeakClassicResource {
    Listener(WeakResource<ListenerState>),
    Connected(WeakResource<SocketState>),
    Datagram(WeakResource<UdpSocketState>),
}

/// Weak lookup of the original allocation published under one exact port.
/// This is a provider locator, not live port membership or an owner route.
#[derive(Clone)]
#[doc(hidden)]
pub struct ClassicPortLocator {
    identity_domain: dreamvm_term::VmIdentityDomain,
    port: dreamvm_term::Port,
    resource: WeakClassicResource,
}

impl ClassicPortLocator {
    /// Check the original VM identity without upgrading resource ownership.
    #[must_use]
    pub fn matches_port(&self, port: &dreamvm_term::Port) -> bool {
        port.local_parts(&self.identity_domain).is_some() && &self.port == port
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

impl ClassicPortResource {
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
        }
    }

    /// Resolve the exact typed backing of a freshly prepared resource.
    /// This does not establish port membership or accept an arbitrary VM route.
    #[must_use]
    pub fn from_resource_ref(
        reference: &ResourceRef,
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
            resource,
            monitors,
            deliveries,
        })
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

    /// Observe the driver name and current mode from the canonical resource.
    /// Closed or poisoned resources have no accessible metadata.
    #[must_use]
    pub fn driver_metadata(&self) -> Option<(&'static str, bool)> {
        match &self.resource {
            ClassicResource::Listener(resource) => resource
                .with_value(|state| ("tcp_inet", state.soft_opts().binary_mode))
                .ok(),
            ClassicResource::Connected(resource) => resource
                .with_value(|state| ("tcp_inet", state.soft_opts().binary_mode))
                .ok(),
            ClassicResource::Datagram(resource) => resource
                .with_value(|state| ("udp_inet", state.binary_mode()))
                .ok(),
        }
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
    ///
    /// # Errors
    /// Returns the first contained incident after attempting every close phase.
    pub fn close_with_reason(&self, reason: &dreamvm_term::OwnedTerm) -> std::thread::Result<()> {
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
        match &self.resource {
            ClassicResource::Connected(resource) => {
                if let Ok((inner, delivery)) =
                    resource.with_value(|state| (state.clone_inner(), state.delivery_id()))
                {
                    if let Some(id) = delivery {
                        contain(&mut || self.deliveries.deregister(id));
                    }
                    contain(&mut || crate::resource::socket_close(&inner));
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
        contain(&mut || crate::tcp::mark_closed(&reference));
        contain(&mut || {
            crate::tcp::notify_retained_socket_down(
                &self.monitors,
                reference.as_ptr() as usize,
                reason,
            )
        });
        match incident {
            Some(incident) => Err(incident),
            None => Ok(()),
        }
    }
}
