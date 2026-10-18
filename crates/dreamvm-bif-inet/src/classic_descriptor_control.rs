//! Accepted descriptor mutation on the original canonical classic Home row.
use crate::classic_port::{ClassicPortResource, ClassicResource};
use crate::inet_driver_selected::{FdopenDescriptor, InetDriverOpenError, InetDriverProtocol};
use crate::socket_descriptor::ClassicSocket;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

enum DescriptorAction {
    Replace(FdopenDescriptor),
    ReplaceDatagram(
        dreamvm_resources::Resource<crate::udp::UdpSocketState>,
        FdopenDescriptor,
    ),
    Ignore(bool),
    Bind {
        address: socket2::SockAddr,
        requested_port: u16,
    },
    Listen(u16),
    Error(&'static str),
}

/// Original descriptor, admitted reply storage and callback activity.
#[doc(hidden)]
pub struct PreparedClassicDescriptorControl {
    socket: Option<Arc<ClassicSocket>>,
    closed: Option<Arc<AtomicBool>>,
    role: Option<Arc<std::sync::Mutex<crate::resource::TcpRole>>>,
    action: DescriptorAction,
    reply: Vec<u8>,
    activity: Arc<dreamvm_resources::port_profile::PortActivityToken>,
}

impl PreparedClassicDescriptorControl {
    /// Lend the original callback activity before executing its host effects.
    #[must_use]
    pub fn activity(&self) -> &Arc<dreamvm_resources::port_profile::PortActivityToken> {
        &self.activity
    }
    /// Execute once after caller and reply admission; refusal is a terminal reply.
    ///
    /// # Panics
    /// Panics if an internal descriptor action has no admitted socket source.
    pub fn execute(mut self) -> Vec<u8> {
        let mut read_waker = None;
        let mut write_waker = None;
        let mut bound_port = None;
        let result = if self
            .closed
            .as_ref()
            .is_some_and(|closed| closed.load(Ordering::Acquire))
        {
            Err("einval")
        } else {
            match self.action {
                DescriptorAction::Error(error) => Err(error),
                DescriptorAction::ReplaceDatagram(socket, descriptor) => socket
                    .with_value(crate::udp::UdpSocketState::clone_inner)
                    .map_err(|_| "einval")
                    .and_then(|inner| {
                        // End the Resource loan before taking active/descriptor locks.
                        if inner.is_closed() {
                            return Err("einval");
                        }
                        descriptor
                            .inspect()
                            .map_err(error_name)
                            .and_then(|_| inner.replace_original_descriptor(descriptor))
                    }),
                DescriptorAction::Replace(descriptor) => descriptor
                    .inspect()
                    .map_err(error_name)
                    .and_then(|(connected, _)| {
                        let mut role = self
                            .role
                            .as_ref()
                            .expect("admitted original TCP role")
                            .lock()
                            .expect("TCP role mutex poisoned");
                        let socket = self.socket.as_ref().expect("admitted original descriptor");
                        socket
                            .replace(descriptor.fd, (descriptor.family, descriptor.kind))
                            .map_err(|error| crate::classic_error::classic_error_name(&error))?;
                        *role = if connected {
                            crate::resource::TcpRole::Connected
                        } else {
                            crate::resource::TcpRole::Open
                        };
                        if connected {
                            read_waker = socket.read_waker();
                            write_waker = socket.write_waker();
                        }
                        Ok(())
                    }),
                DescriptorAction::Bind {
                    address,
                    requested_port,
                } => {
                    let _role = self
                        .role
                        .as_ref()
                        .expect("admitted original TCP role")
                        .lock()
                        .expect("TCP role mutex poisoned");
                    let socket = self.socket.as_ref().expect("admitted original descriptor");
                    socket
                        .with_descriptor(|descriptor| descriptor.bind(&address))
                        .map_err(|error| crate::classic_error::classic_error_name(&error))
                        .map(|()| {
                            bound_port = Some(if requested_port == 0 {
                                socket
                                    .with_descriptor(|descriptor| descriptor.address(false))
                                    .ok()
                                    .and_then(|address| {
                                        address.as_socket().map(|address| address.port())
                                    })
                                    .unwrap_or(0)
                            } else {
                                requested_port
                            });
                        })
                }
                DescriptorAction::Listen(backlog) => {
                    let mut role = self
                        .role
                        .as_ref()
                        .expect("admitted original TCP role")
                        .lock()
                        .expect("TCP role mutex poisoned");
                    self.socket
                        .as_ref()
                        .expect("admitted original descriptor")
                        .with_descriptor(|descriptor| descriptor.listen(i32::from(backlog)))
                        .map_err(|error| crate::classic_error::classic_error_name(&error))
                        .map(|()| *role = crate::resource::TcpRole::Listening)
                }
                DescriptorAction::Ignore(ignored) => self
                    .socket
                    .as_ref()
                    .expect("admitted original descriptor")
                    .set_ignored(ignored)
                    .map_err(|_| "einval"),
            }
        };
        match result {
            Ok(()) => {
                self.reply.push(1);
                if let Some(port) = bound_port {
                    self.reply.extend_from_slice(&port.to_be_bytes());
                }
            }
            Err(error) => {
                self.reply.push(0);
                self.reply.extend_from_slice(error.as_bytes());
            }
        }
        if let Some(waker) = read_waker {
            waker.wake();
        }
        if let Some(waker) = write_waker {
            waker.wake();
        }
        self.reply
    }
}

fn error_name(error: InetDriverOpenError) -> &'static str {
    match error {
        InetDriverOpenError::UnsupportedFamily => "eafnosupport",
        InetDriverOpenError::UnsupportedProtocol => "eprotonosupport",
        InetDriverOpenError::ResourceLimit => "system_limit",
        InetDriverOpenError::Host(error) => crate::classic_error::classic_error_name(&error),
        InetDriverOpenError::BadSequence | InetDriverOpenError::Invalid => "einval",
    }
}

impl ClassicPortResource {
    /// Prepare a descriptor callback on this same live stream allocation.
    ///
    /// # Errors
    /// Allocation refusal preserves the original request before mutation.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "refusal retains the original Home request"
    )]
    pub fn prepare_descriptor_control(
        &self,
        operation: u32,
        data: &[u8],
    ) -> Result<Option<PreparedClassicDescriptorControl>, ()> {
        if !matches!(
            operation,
            0x03f1_a306 | 0x03f1_a30d | 0x03f1_a31b | 0x03f1_a31c
        ) {
            return Ok(None);
        }
        let mut reply = Vec::new();
        reply.try_reserve_exact(64).map_err(|_| ())?;
        let activity = self.activity_source().ok_or(())?.reserve()?;
        let (socket, closed, role, datagram) = match self.original_resource() {
            ClassicResource::Connected(socket) => socket
                .with_value(|state| {
                    (
                        Some(state.inner().socket_fd.clone()),
                        Some(state.inner().closed.clone()),
                        Some(state.inner().role.clone()),
                        None,
                    )
                })
                .map_err(|_| ())?,
            ClassicResource::Datagram(socket) if operation == 0x03f1_a30d => {
                (None, None, None, Some(socket.clone()))
            }
            _ => (None, None, None, None),
        };
        let action = if let Some(inner) = datagram {
            match FdopenDescriptor::parse(InetDriverProtocol::Udp, data) {
                Ok(descriptor) => DescriptorAction::ReplaceDatagram(inner, descriptor),
                Err(error) => DescriptorAction::Error(error_name(error)),
            }
        } else if let Some(socket) = socket.as_ref() {
            if operation == 0x03f1_a306 {
                let family = socket.address_family();
                match crate::inet_driver_selected::linked_address(data, family) {
                    Ok((address, requested_port)) => DescriptorAction::Bind {
                        address,
                        requested_port,
                    },
                    Err(error) => DescriptorAction::Error(bind_error_name(error)),
                }
            } else if operation == 0x03f1_a31b {
                match data {
                    [high, low] => DescriptorAction::Listen(u16::from_be_bytes([*high, *low])),
                    _ => DescriptorAction::Error("einval"),
                }
            } else if operation == 0x03f1_a30d {
                match FdopenDescriptor::parse(InetDriverProtocol::Tcp, data) {
                    Ok(descriptor) => DescriptorAction::Replace(descriptor),
                    Err(error) => DescriptorAction::Error(error_name(error)),
                }
            } else if socket
                .with_descriptor(|descriptor| descriptor.address(true))
                .is_err()
            {
                DescriptorAction::Error("enotconn")
            } else {
                match data.first() {
                    Some(0) => DescriptorAction::Ignore(false),
                    Some(1) => DescriptorAction::Ignore(true),
                    _ => DescriptorAction::Error("einval"),
                }
            }
        } else if operation == 0x03f1_a31c {
            DescriptorAction::Error("enotconn")
        } else {
            return Ok(None);
        };
        Ok(Some(PreparedClassicDescriptorControl {
            socket,
            closed,
            role,
            action,
            reply,
            activity,
        }))
    }
}

pub(crate) fn bind_error_name(error: crate::InetDriverBindError) -> &'static str {
    match error {
        crate::InetDriverBindError::Invalid => "einval",
        crate::InetDriverBindError::BadPort => "exbadport",
        crate::InetDriverBindError::UnsupportedFamily => "eafnosupport",
        crate::InetDriverBindError::Host(error) => crate::classic_error::classic_error_name(&error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn canonical_datagram_closed_refusal_precedes_donor_inspection() {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        let source = ClassicSocket::owned(socket.into()).unwrap();
        let state = crate::udp::UdpSocketState::with_mode(
            crate::resource::DatagramSocket::External(source),
            None,
            true,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        );
        let inner = state.clone_inner();
        let resource = dreamvm_resources::Resource::new_unregistered(state);
        crate::udp::udp_socket_close(&inner);
        let domain = dreamvm_term::VmIdentityDomain::new();
        let activity = dreamvm_resources::port_profile::PortActivitySource::new(
            domain.mint_port(1).unwrap(),
            dreamvm_resources::port_profile::PortProfileJournal::new(Arc::new(
                tokio::sync::Notify::new(),
            )),
        )
        .reserve()
        .unwrap();
        let callback = PreparedClassicDescriptorControl {
            socket: None,
            closed: None,
            role: None,
            action: DescriptorAction::ReplaceDatagram(
                resource,
                FdopenDescriptor {
                    fd: -1,
                    bound: true,
                    family: 1,
                    kind: 2,
                },
            ),
            reply: Vec::with_capacity(64),
            activity,
        };
        assert_eq!(callback.execute(), b"\0einval");
    }
}
