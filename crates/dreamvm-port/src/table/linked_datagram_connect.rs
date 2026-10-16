//! Synchronous linked UDP CONNECT retained by its original Home request.
#![forbid(unsafe_code)]
use super::*;
use std::task::Poll;

/// Sole admitted reconnect source and preallocated synchronous control reply.
#[doc(hidden)]
pub struct PreparedLinkedDatagramConnect {
    port: DreamPort,
    resource: dreamvm_term::ResourceRef,
    future: Option<dreamvm_bif_inet::PreparedClassicDatagramConnect>,
    result: Option<Result<(), erly_symbols::Atom>>,
    reply: Vec<u8>,
    activity: Arc<crate::profile_activity::PortActivityToken>,
    runtime: tokio::runtime::Handle,
    wake: Arc<ClassicAsyncAcceptWake>,
}
impl PreparedLinkedDatagramConnect {
    /// Original full Port identity, including its VM generation.
    pub fn port(&self) -> &DreamPort {
        &self.port
    }

    /// Enter the original callback without borrowing its table.
    pub fn activate(&self) {
        let _ = self.activity.activate();
    }

    /// Poll the original reconnect body without running a caller continuation.
    ///
    /// # Panics
    /// Panics if the original future is missing from its admitted source.
    pub fn poll_host(&mut self, table: &PortTable) -> Poll<()> {
        if self.result.is_some() {
            return Poll::Ready(());
        }
        let live = self.port.local_parts(&table.identity_domain).is_some_and(|key| {
            matches!(table.classic_ports.get(&key), Some(ClassicPortSeat::Live { port, resource, .. })
                if port == &self.port && resource.as_resource_ref().as_ptr() == self.resource.as_ptr()
                    && resource.owner().is_some())
        });
        if !live {
            self.result = Some(Err(erly_symbols::Atom::known("closed")));
            return Poll::Ready(());
        }
        if !self.wake.nominated.swap(false, Ordering::AcqRel) {
            return Poll::Pending;
        }
        let _entered = self.runtime.enter();
        let waker = std::task::Waker::from(Arc::clone(&self.wake));
        let mut context = std::task::Context::from_waker(&waker);
        match self
            .future
            .as_mut()
            .expect("original admitted reconnect")
            .poll(&mut context)
        {
            Poll::Pending => Poll::Pending,
            Poll::Ready(result) => {
                self.result = Some(result);
                Poll::Ready(())
            }
        }
    }

    /// Withdraw the already reserved result only after the host body settles.
    ///
    /// # Panics
    /// Panics if no unconsumed settled result exists.
    pub fn take_reply(&mut self) -> Vec<u8> {
        match self.result.take().expect("one settled original reconnect") {
            Ok(()) => self.reply.push(1),
            Err(reason) => {
                self.reply.push(0);
                self.reply.extend_from_slice(reason.as_str().as_bytes());
            }
        }
        std::mem::take(&mut self.reply)
    }

    /// Retire independent original sources after restoring the table loan.
    ///
    /// # Errors
    /// Returns the first contained source or callback retirement incident.
    pub fn retire(self) -> std::thread::Result<()> {
        let Self {
            future,
            resource,
            activity,
            reply,
            port,
            result,
            runtime,
            wake,
        } = self;
        let mut first = None;
        for retired in [
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(future))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(resource))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(reply))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(result))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(runtime))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(wake))),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(activity))),
        ] {
            PortTable::retain_first_incident(&mut first, retired);
        }
        first.map_or(Ok(()), Err)
    }
}

impl PortTable {
    /// Admit CONNECT against the exact canonical datagram allocation.
    ///
    /// # Errors
    /// Refusal precedes callback activity and host effects.
    #[doc(hidden)]
    pub fn prepare_linked_datagram_connect(
        &self,
        port: &DreamPort,
        data: &[u8],
        runtime: tokio::runtime::Handle,
    ) -> Result<Option<PreparedLinkedDatagramConnect>, crate::ResidentPortControlError> {
        use crate::ResidentPortControlError as Error;
        let key = self.require_local_port(port).map_err(|_| Error::Badarg)?;
        let Some(ClassicPortSeat::Live {
            port: actual,
            resource,
            ..
        }) = self.classic_ports.get(&key)
        else {
            return Ok(None);
        };
        if actual != port {
            return Err(Error::Badarg);
        }
        if !matches!(
            resource.backend_module(),
            Some("inet_udp" | "inet6_udp" | "local_udp")
        ) {
            return Ok(None);
        }
        let activity = resource
            .activity_source()
            .ok_or(Error::Badarg)?
            .reserve()
            .map_err(|_| Error::SystemLimit)?;
        let prepared = resource
            .prepare_datagram_connect(data)
            .map_err(|_| Error::SystemLimit)?;
        let (future, result) = match prepared {
            Ok(future) => (Some(future), None),
            Err(error) => (None, Some(Err(error))),
        };
        let mut reply = Vec::new();
        reply
            .try_reserve_exact(32)
            .map_err(|_| Error::SystemLimit)?;
        Ok(Some(PreparedLinkedDatagramConnect {
            port: port.clone(),
            resource: resource.as_resource_ref(),
            future,
            result,
            reply,
            activity,
            runtime,
            wake: Arc::new(ClassicAsyncAcceptWake {
                nominated: std::sync::atomic::AtomicBool::new(true),
                notify: Arc::clone(&self.data_notify),
            }),
        }))
    }
}
