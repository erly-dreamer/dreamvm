//! Preadmitted raw TCP shutdown for the original canonical Port Home.
use std::sync::Arc;

/// Original callback and activity, with destination reply storage admitted first.
#[doc(hidden)]
pub struct PreparedClassicShutdownControl {
    callback: PreparedClassicShutdownCallback,
    activity: Arc<dreamvm_resources::port_profile::PortActivityToken>,
}
impl PreparedClassicShutdownControl {
    /// End the table loan before profile activation and the host callback.
    #[must_use]
    pub fn into_parts(
        self,
    ) -> (
        PreparedClassicShutdownCallback,
        Arc<dreamvm_resources::port_profile::PortActivityToken>,
    ) {
        (self.callback, self.activity)
    }
}
/// One original callback retaining the exact immutable socket source.
#[doc(hidden)]
pub struct PreparedClassicShutdownCallback {
    inner: Option<crate::resource::SocketInner>,
    how: Option<std::net::Shutdown>,
    error: Option<erly_symbols::Atom>,
    reply: Vec<u8>,
    deferred: Option<crate::resource::PreparedDeferredShutdown>,
}
impl PreparedClassicShutdownCallback {
    /// Execute only the admitted original effect and return its owned reply.
    ///
    /// # Panics
    /// Panics if an internally prepared success callback lacks its qualified
    /// connected source or validated shutdown direction.
    pub fn execute(mut self) -> Vec<u8> {
        let result = match self.error.take() {
            Some(error) => Err(error),
            None if self.how.is_none() => crate::resource::socket_shutdown_driver_invalid(
                self.inner.as_ref().expect("connected original source"),
            )
            .map_err(|error| crate::classic_error::classic_error_atom(&error)),
            None if self.deferred.is_some() => crate::resource::socket_shutdown_driver_or_defer(
                self.inner.as_ref().expect("connected original source"),
                self.how.expect("validated shutdown direction"),
                self.deferred.take().expect("one original deferred source"),
            )
            .map_err(|error| crate::classic_error::classic_error_atom(&error)),
            None => crate::resource::socket_shutdown_driver_immediate(
                self.inner.as_ref().expect("connected original source"),
                self.how.expect("validated shutdown direction"),
            )
            .map_err(|error| crate::classic_error::classic_error_atom(&error)),
        };
        match result {
            Ok(()) => self.reply.push(1),
            Err(error) => {
                self.reply.push(0);
                self.reply.extend_from_slice(error.as_str().as_bytes());
            }
        }
        self.reply
    }
}
impl crate::classic_port::ClassicPortResource {
    /// Admit raw shutdown against this original canonical socket allocation.
    /// Pending-output shutdown retains the original request until its complete
    /// deferred syscall and driver-error consumer is joined.
    ///
    /// # Errors
    /// Returns source-preserving storage or deferred-output refusal before effect.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "internal admission refusal retains the original Home request"
    )]
    pub fn prepare_control_shutdown(
        &self,
        operation: u32,
        data: &[u8],
        home: usize,
    ) -> Result<Option<PreparedClassicShutdownControl>, ()> {
        if operation != 0x03f1_a32c {
            return Ok(None);
        }
        let socket = match self.original_resource() {
            crate::classic_port::ClassicResource::Connected(socket) => Some(socket),
            _ => None,
        };
        let inner = socket.and_then(|socket| socket.with_value(|state| state.clone_inner()).ok());
        // inet_drv checks connected state before the request length.
        let mut error = if self
            .driver_metadata()
            .is_some_and(|(name, _)| name == "udp_inet")
        {
            Some(erly_symbols::Atom::known("einval"))
        } else if inner
            .as_ref()
            .is_none_or(|inner| !crate::resource::socket_driver_is_connected(inner))
        {
            Some(erly_symbols::Atom::known("enotconn"))
        } else {
            None
        };
        let how = match data {
            [0] => Some(std::net::Shutdown::Read),
            [1] => Some(std::net::Shutdown::Write),
            [2] => Some(std::net::Shutdown::Both),
            [_] => None,
            _ => {
                if error.is_none() {
                    error = Some(erly_symbols::Atom::known("einval"));
                }
                None
            }
        };
        let deferred = if let Some(direction) = how
            && error.is_none()
            && direction != std::net::Shutdown::Read
        {
            let socket = socket.ok_or(())?;
            let notice = self
                .control_deliveries()
                .prepare_driver_failure_notice(
                    self.owner().ok_or(())?,
                    self.control_port().clone(),
                    home,
                )
                .map_err(|_| ())?;
            Some(crate::resource::PreparedDeferredShutdown::new(
                socket.downgrade(),
                direction,
                notice,
            ))
        } else {
            None
        };
        let mut reply = Vec::new();
        reply.try_reserve_exact(64).map_err(|_| ())?;
        let activity = self.activity_source().ok_or(())?.reserve()?;
        Ok(Some(PreparedClassicShutdownControl {
            callback: PreparedClassicShutdownCallback {
                inner,
                how,
                error,
                reply,
                deferred,
            },
            activity,
        }))
    }
}
