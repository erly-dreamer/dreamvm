//! TCP port reservations for acceptance-process startup.
//!
//! Asking the OS for an ephemeral port and immediately closing the listener
//! does not reserve that port for a later child process. This helper keeps the
//! listener open while the rest of a cluster is assembled. Callers release one
//! reservation immediately before launching its owner, then wait for that
//! owner's listener before releasing the next reservation.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener};

/// A wildcard TCP listener held open to reserve its assigned port.
///
/// Wildcard binding matches DREAM's distribution listener. Reserving only the
/// loopback address could still select a port already used on another local
/// interface, then fail when the daemon binds `0.0.0.0:port`.
#[derive(Debug)]
pub struct TcpPortReservation {
    listener: TcpListener,
}

impl TcpPortReservation {
    /// Ask the OS for an unused TCP port and keep it bound.
    ///
    /// # Errors
    ///
    /// Returns the underlying `io::Error` if the OS cannot grant a wildcard
    /// bind (typically because the ephemeral port range is exhausted).
    pub fn reserve() -> io::Result<Self> {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))?;
        Ok(Self { listener })
    }

    /// Return the reserved port without releasing it.
    ///
    /// # Panics
    ///
    /// Never panics in practice: the only way to construct a
    /// `TcpPortReservation` is [`Self::reserve`], which already bound the
    /// listener successfully, so `local_addr` cannot fail here.
    pub fn port(&self) -> u16 {
        self.listener
            .local_addr()
            .expect("a bound TCP listener has a local address")
            .port()
    }

    /// Release the listener and return the port for the child being launched.
    pub fn release(self) -> u16 {
        self.port()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reservation_holds_the_wildcard_port_until_release() {
        let reservation = TcpPortReservation::reserve().expect("reserve an ephemeral port");
        let port = reservation.port();

        let conflict = TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)));
        assert!(conflict.is_err(), "the reservation must retain the bind");

        assert_eq!(reservation.release(), port);
        TcpListener::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)))
            .expect("release makes the port available to the launched owner");
    }

    #[test]
    fn simultaneous_reservations_are_distinct() {
        let reservations = (0..8)
            .map(|_| TcpPortReservation::reserve().expect("reserve an ephemeral port"))
            .collect::<Vec<_>>();
        let mut ports = reservations
            .iter()
            .map(TcpPortReservation::port)
            .collect::<Vec<_>>();
        ports.sort_unstable();
        ports.dedup();

        assert_eq!(ports.len(), reservations.len());
    }
}
