//! Same-resource classic socket ownership for the canonical port table.

use crate::resource::{ListenerState, SocketState};
use crate::udp::UdpSocketState;
use dreamvm_resources::Resource;
use dreamvm_term::{Pid, ResourceRef};

/// Typed strong owner for a canonical classic port's existing socket resource.
/// No socket state is copied and no provider registry is consulted.
#[doc(hidden)]
pub enum ClassicPortResource {
    /// Existing TCP listener allocation.
    Listener(Resource<ListenerState>),
    /// Existing connected TCP allocation.
    Connected(Resource<SocketState>),
    /// Existing UDP allocation.
    Datagram(Resource<UdpSocketState>),
}

impl ClassicPortResource {
    /// Resolve the exact typed backing of a freshly prepared resource.
    /// This does not establish port membership or accept an arbitrary VM route.
    #[must_use]
    pub fn from_resource_ref(reference: &ResourceRef) -> Option<Self> {
        if let Ok(resource) = Resource::<SocketState>::from_resource_ref(reference) {
            return Some(Self::Connected(resource));
        }
        if let Ok(resource) = Resource::<ListenerState>::from_resource_ref(reference) {
            return Some(Self::Listener(resource));
        }
        Resource::<UdpSocketState>::from_resource_ref(reference)
            .ok()
            .map(Self::Datagram)
    }

    /// Observe the current owner from the same state changed by transfer.
    /// Closed or poisoned resources have no accessible owner.
    #[must_use]
    pub fn owner(&self) -> Option<Pid> {
        match self {
            Self::Listener(resource) => resource.with_value(ListenerState::owner).ok().flatten(),
            Self::Connected(resource) => resource.with_value(SocketState::owner).ok().flatten(),
            Self::Datagram(resource) => resource.with_value(UdpSocketState::owner).ok().flatten(),
        }
    }

    /// Borrow a source handle to the same allocation, without copying state.
    #[must_use]
    pub fn as_resource_ref(&self) -> ResourceRef {
        match self {
            Self::Listener(resource) => resource.as_resource_ref(),
            Self::Connected(resource) => resource.as_resource_ref(),
            Self::Datagram(resource) => resource.as_resource_ref(),
        }
    }
}
