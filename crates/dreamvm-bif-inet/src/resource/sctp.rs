//! The SCTP descriptor and its pending-connect registry.

/// A `gen_sctp` descriptor plus the connect handshake state the reader task
/// consults.
pub(crate) struct SctpDescriptor {
    io: tokio::io::unix::AsyncFd<socket2::Socket>,
    /// An active reader can finish one receive while a concurrent mode change
    /// makes the socket passive. Preserve that message for the next passive
    /// receive instead of stranding it in the active delivery channel.
    parked_receive: std::sync::Mutex<std::collections::VecDeque<crate::sctp::DecodedMessage>>,
    /// A `gen_sctp:connect` awaiting its `#sctp_assoc_change{}`.
    ///
    /// On an active socket the reader task owns the descriptor, so the connect
    /// trap cannot read the notification itself. It parks here instead and the
    /// reader hands the matching event over rather than delivering it --
    /// reproducing `inet_sctp:connect_get_assoc/5`, which consumes the message
    /// out of the caller's mailbox.
    pending_connect: std::sync::Mutex<SctpPendingConnects>,
}

/// A receipt for exactly one association waiter. It contains no process term
/// or descriptor coordinate and remains distinct after a waiter is consumed.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) struct SctpPendingConnectReceipt(u64);

#[derive(Default)]
pub(super) struct SctpPendingConnects {
    next_receipt: u64,
    waiters: std::collections::VecDeque<crate::sctp::PendingConnect>,
}

impl SctpDescriptor {
    /// Wrap a bound, non-blocking SCTP descriptor.
    pub(crate) fn new(io: tokio::io::unix::AsyncFd<socket2::Socket>) -> Self {
        Self {
            io,
            parked_receive: std::sync::Mutex::new(std::collections::VecDeque::new()),
            pending_connect: std::sync::Mutex::new(SctpPendingConnects::default()),
        }
    }

    /// Return the oldest message read by an active reader after it went
    /// passive, before looking at newer messages in the kernel queue.
    pub(crate) fn take_parked_receive(&self) -> Option<crate::sctp::DecodedMessage> {
        self.parked_receive
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
    }

    /// Retain an in-flight read for the passive path. The active reader stops
    /// reading at zero budget, so at most its one in-flight result is parked.
    pub(crate) fn park_received(&self, message: crate::sctp::DecodedMessage) {
        self.parked_receive
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push_back(message);
    }

    /// The readiness handle, for `readable()` / `writable()`.
    pub(crate) fn io(&self) -> &tokio::io::unix::AsyncFd<socket2::Socket> {
        &self.io
    }

    /// The underlying descriptor, for the option and `msghdr` calls.
    pub(crate) fn socket(&self) -> &socket2::Socket {
        self.io.get_ref()
    }

    /// Park a connect awaiting the association notification from `peer`.
    pub(crate) fn park_pending_connect(
        &self,
        peer: std::net::SocketAddr,
    ) -> Result<
        (
            SctpPendingConnectReceipt,
            tokio::sync::oneshot::Receiver<dreamvm_resources::socket_delivery::SctpEvent>,
        ),
        (),
    > {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let mut pending = self
            .pending_connect
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let next = pending.next_receipt.checked_add(1).ok_or(())?;
        pending.waiters.try_reserve(1).map_err(|_| ())?;
        pending.next_receipt = next;
        let receipt = SctpPendingConnectReceipt(next);
        pending.waiters.push_back(crate::sctp::PendingConnect {
            receipt,
            peer,
            reply: tx,
        });
        Ok((receipt, rx))
    }

    /// Take the parked connect if `peer` is the association it is waiting for.
    pub(crate) fn take_pending_connect(
        &self,
        peer: std::net::SocketAddr,
    ) -> Option<crate::sctp::PendingConnect> {
        let mut pending = self
            .pending_connect
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let index = pending
            .waiters
            .iter()
            .position(|waiter| waiter.peer == peer)?;
        pending.waiters.remove(index)
    }

    /// Retire only the waiter's own receipt on completion or cancellation.
    pub(crate) fn clear_pending_connect(&self, receipt: SctpPendingConnectReceipt) {
        let mut pending = self
            .pending_connect
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(index) = pending
            .waiters
            .iter()
            .position(|waiter| waiter.receipt == receipt)
        {
            pending.waiters.remove(index);
        }
    }
}

pub(super) fn unsupported_for_sctp() -> std::io::Error {
    std::io::Error::from_raw_os_error(libc::EOPNOTSUPP)
}
