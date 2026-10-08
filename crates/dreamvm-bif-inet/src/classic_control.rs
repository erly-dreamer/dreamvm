//! Raw query preparation for the original canonical classic socket row.
use dreamvm_term::ResourceRef;

#[derive(Debug)]
pub(crate) enum ClassicControlFailure {
    Storage,
    Driver(&'static str),
}

/// An admitted reply and callback activity from the original socket source.
#[doc(hidden)]
pub struct PreparedClassicControlQuery {
    reply: Vec<u8>,
    activity: std::sync::Arc<dreamvm_resources::port_profile::PortActivityToken>,
}
impl PreparedClassicControlQuery {
    /// Transfer the prepared bytes and original activity for guard-free publication.
    #[must_use]
    pub fn into_parts(
        self,
    ) -> (
        Vec<u8>,
        std::sync::Arc<dreamvm_resources::port_profile::PortActivityToken>,
    ) {
        (self.reply, self.activity)
    }
}

pub(crate) fn query(
    resource: &ResourceRef,
    operation: u32,
    data: &[u8],
    active: dreamvm_resources::socket_delivery::ActiveMode,
) -> Result<Option<Vec<u8>>, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    let command = operation.checked_sub(0x03f1_a300);
    let reply = match command {
        Some(8) => crate::inet_getopts::classic_control_getopts(resource, data, active),
        Some(11) => stats(resource, data),
        Some(12) => hostname(data),
        Some(4 | 5) => name(resource, command == Some(4)),
        _ => return Ok(None),
    };
    match reply {
        Ok(reply) => Ok(Some(reply)),
        Err(Error::Storage) => Err(Error::Storage),
        Err(Error::Driver(error)) => {
            let mut reply = Vec::new();
            reply
                .try_reserve_exact(1 + error.len())
                .map_err(|_| Error::Storage)?;
            reply.push(0);
            reply.extend_from_slice(error.as_bytes());
            Ok(Some(reply))
        }
    }
}
fn stats(resource: &ResourceRef, data: &[u8]) -> Result<Vec<u8>, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    let size = data
        .iter()
        .try_fold(1_usize, |size, id| {
            size.checked_add(if matches!(id, 9 | 10) { 9 } else { 5 })
        })
        .ok_or(Error::Driver("einval"))?;
    let mut reply = Vec::new();
    // inet_ctl GETSTAT returns an empty result before validating the IDs
    // when the fixed-width destination exceeds the driver's bound.
    if size > 64 * 1024 {
        return Ok(reply);
    }
    reply.try_reserve_exact(size).map_err(|_| Error::Storage)?;
    let values = if let Some(socket) = crate::tcp::lookup_socket(resource) {
        socket
            .with_value(|state| state.clone_inner().stats.snapshot())
            .ok()
    } else if crate::tcp::lookup_listener(resource).is_some() {
        Some([0; 10])
    } else if let Some(socket) = crate::udp::lookup_udp(resource) {
        socket
            .with_value(|state| state.clone_inner().stats.snapshot())
            .ok()
    } else {
        None
    }
    .ok_or(Error::Driver("einval"))?;
    reply.push(1);
    for &id in data {
        let index = match id {
            1 => 1,
            2 => 2,
            3 => 3,
            4 => 4,
            5 => 6,
            6 => 7,
            7 => 8,
            8 => 9,
            9 => 0,
            10 => 5,
            _ => return Err(Error::Driver("einval")),
        };
        reply.push(id);
        if matches!(id, 9 | 10) {
            reply.extend_from_slice(&values[index].to_be_bytes());
        } else {
            reply.extend_from_slice(&(values[index] as u32).to_be_bytes());
        }
    }
    Ok(reply)
}
fn name(resource: &ResourceRef, peer: bool) -> Result<Vec<u8>, ClassicControlFailure> {
    use crate::resource::Endpoint;
    use ClassicControlFailure as Error;
    let endpoint = if let Some(socket) = crate::tcp::lookup_socket(resource) {
        socket
            .with_value(|state| {
                let inner = state.clone_inner();
                if peer {
                    inner.peer_addr.clone()
                } else {
                    inner.local_addr.clone()
                }
            })
            .ok()
            .flatten()
    } else if let Some(listener) = crate::tcp::lookup_listener(resource) {
        if peer {
            None
        } else {
            listener.with_value(|state| state.local_addr()).ok()
        }
    } else if peer {
        crate::udp::try_udp_peer_addr(resource)
    } else {
        crate::udp::try_udp_local_addr(resource)
    }
    .ok_or(Error::Driver(if peer { "enotconn" } else { "einval" }))?;
    let size = match &endpoint {
        Endpoint::Inet(address) => {
            if address.is_ipv4() {
                8
            } else {
                20
            }
        }
        Endpoint::Unix(path) => 3 + path.len(),
    };
    let mut reply = Vec::new();
    reply.try_reserve_exact(size).map_err(|_| Error::Storage)?;
    reply.push(1);
    match endpoint {
        Endpoint::Inet(address) => {
            reply.push(if address.is_ipv4() { 1 } else { 2 });
            reply.extend_from_slice(&address.port().to_be_bytes());
            match address.ip() {
                std::net::IpAddr::V4(ip) => reply.extend_from_slice(&ip.octets()),
                std::net::IpAddr::V6(ip) => reply.extend_from_slice(&ip.octets()),
            }
        }
        Endpoint::Unix(path) => {
            let size = u8::try_from(path.len()).map_err(|_| Error::Driver("einval"))?;
            reply.extend_from_slice(&[5, size]);
            reply.extend_from_slice(&path);
        }
    }
    Ok(reply)
}

impl crate::classic_port::ClassicPortResource {
    /// Prepare raw query bytes from this original canonical socket allocation.
    /// Unsupported control commands remain outside this query-only boundary.
    ///
    /// # Errors
    /// Storage refusal leaves the original Home request and socket unchanged.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "internal admission refusal retains the original Home request"
    )]
    pub fn prepare_control_query(
        &self,
        operation: u32,
        data: &[u8],
    ) -> Result<Option<PreparedClassicControlQuery>, ()> {
        if operation == 0x03f1_a300 + 16 {
            // inet_drv.c GETSTATUS ignores request data and returns the
            // original descriptor state as four big-endian bytes.
            let status = self.control_descriptor_status().ok_or(())?;
            let mut reply = Vec::new();
            reply.try_reserve_exact(5).map_err(|_| ())?;
            reply.push(1);
            reply.extend_from_slice(&status.to_be_bytes());
            let activity = self.activity_source().ok_or(())?.reserve()?;
            return Ok(Some(PreparedClassicControlQuery { reply, activity }));
        }
        let resource = self.as_resource_ref();
        let reply = match query(
            &resource,
            operation,
            data,
            self.control_active_mode().ok_or(())?,
        ) {
            Ok(Some(reply)) => reply,
            Ok(None) => return Ok(None),
            Err(_) => return Err(()),
        };
        let activity = self.activity_source().ok_or(())?.reserve()?;
        Ok(Some(PreparedClassicControlQuery { reply, activity }))
    }
}

fn hostname(data: &[u8]) -> Result<Vec<u8>, ClassicControlFailure> {
    use ClassicControlFailure as Error;
    // OTP inet_drv.c INET_REQ_GETHOSTNAME accepts only an empty request.
    if !data.is_empty() {
        return Err(Error::Driver("einval"));
    }
    let mut reply = Vec::new();
    reply.try_reserve_exact(257).map_err(|_| Error::Storage)?;
    let (bytes, length) = crate::net_nif::hostname_bytes().map_err(Error::Driver)?;
    reply.push(1);
    reply.extend_from_slice(&bytes[..length]);
    Ok(reply)
}
