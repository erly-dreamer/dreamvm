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
    route: crate::ClassicBirthRegistry,
    port: dreamvm_term::Port,
    identity_domain: dreamvm_term::VmIdentityDomain,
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
        route: crate::ClassicBirthRegistry,
        port: dreamvm_term::Port,
        identity_domain: dreamvm_term::VmIdentityDomain,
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
            route,
            port,
            identity_domain,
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
        contain(&mut || drop(removed.take()));
        match incident {
            Some(incident) => Err(incident),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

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
                Some(owner),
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
        let foreign = dreamvm_term::VmIdentityDomain::new();
        let foreign_port = foreign.mint_port(1).unwrap();
        assert_eq!(port, foreign_port);
        drop(identity_owner);
        assert!(
            route
                .remove_classic_locator(&foreign_port, &foreign)
                .is_none()
        );
        canonical
            .close_with_reason(&dreamvm_term::OwnedTerm::portable_atom(
                erly_symbols::Atom::known("normal"),
            ))
            .unwrap();
        assert!(route.remove_classic_locator(&port, &domain).is_none());
        assert!(resource.with_value(ListenerState::owner).is_err());
        assert!(canonical.as_resource_ref().ptr_eq(&external));
    }
}
