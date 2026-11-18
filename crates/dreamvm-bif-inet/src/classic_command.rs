//! Original classic driver command source, dormant until Home admission.

use crate::resource::{
    ClassicSocketSendReply, FrameMode, PacketMode, PreparedClassicSocketSend, SocketInner,
};
use dreamvm_resources::port_profile::PortActivitySource;
use dreamvm_term::ResourceRef;

/// One accepted driver callback result and optional canonical close reason.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the same worker moves its admitted write continuation without another allocation"
)]
pub enum ClassicDriverCommandDisposition {
    /// Publish the original inet reply, then optionally fail the same Port.
    Reply {
        /// Exact original driver result.
        result: Result<(), erly_symbols::Atom>,
        /// A terminal callback requires the original home to close canonically.
        close: Option<erly_symbols::Atom>,
        /// Deliver tcp_closed to the current controlling process at its Home.
        emit_closed: bool,
    },
    /// Publish the original reply while its same worker retains accepted output.
    ReplyAndContinue {
        /// Original accepted callback reply.
        result: Result<(), erly_symbols::Atom>,
        /// Same serialized write position and remaining payload.
        continuation: ClassicTcpCommandContinuation,
    },
    /// Truncated caller framing fails the Port with einval and sends no reply.
    Fatal,
}

/// Accepted canonical output after its original inet reply.
#[doc(hidden)]
pub struct ClassicTcpCommandContinuation(PreparedClassicSocketSend);
impl ClassicTcpCommandContinuation {
    /// Drain the accepted payload without rebuilding its serialization position.
    pub async fn finish(self) {
        let _ = self.0.finish().await;
    }
}

/// The same original raw driver source for UDP and TCP.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "Home retains the original prepared command across refusal without allocating a new owner"
)]
pub enum PreparedClassicDriverCommand {
    /// Existing UDP driver payload and callback.
    Udp(crate::PreparedClassicUdpCommand),
    /// Existing TCP writer with original caller envelope.
    Tcp(PreparedClassicTcpCommand),
}

impl From<crate::PreparedClassicUdpCommand> for PreparedClassicDriverCommand {
    fn from(command: crate::PreparedClassicUdpCommand) -> Self {
        Self::Udp(command)
    }
}
impl From<PreparedClassicTcpCommand> for PreparedClassicDriverCommand {
    fn from(command: PreparedClassicTcpCommand) -> Self {
        Self::Tcp(command)
    }
}
impl PreparedClassicDriverCommand {
    /// Borrow an actual flat driver input, excluding TCP's outputv grammar.
    /// OTP's UDP entry uses packet_inet_command and has no outputv callback.
    #[must_use]
    pub fn flat_receive_command_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Udp(command) => Some(command.receive_command_bytes()),
            Self::Tcp(_) => None,
        }
    }

    /// Borrow TCP's actual outputv bytes and nonempty callback windows.
    #[must_use]
    pub fn outputv_receive_command(&self) -> Option<(&[u8], &[dreamvm_term::RetainedBinaryRange])> {
        match self {
            Self::Tcp(command) => command
                .outputv_windows
                .as_deref()
                .map(|windows| (command.command.as_slice(), windows)),
            Self::Udp(_) => None,
        }
    }

    /// Borrow only the original caller-tag bytes.
    #[must_use]
    pub fn caller_tag_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Udp(command) => command.caller_tag_bytes(),
            Self::Tcp(command) => command.caller_tag_bytes(),
        }
    }
    /// Borrow the original canonical callback activity source.
    #[must_use]
    pub fn activity_source(&self) -> Option<&PortActivitySource> {
        match self {
            Self::Udp(command) => command.activity_source(),
            Self::Tcp(command) => Some(&command.activity),
        }
    }
    /// Admit original payload storage before any callback effect.
    ///
    /// # Errors
    /// Returns refusal with the exact original command retained.
    #[allow(
        clippy::result_unit_err,
        reason = "the original source remains in its same retry seat"
    )]
    pub fn prepare_payload(&mut self) -> Result<(), ()> {
        match self {
            Self::Udp(command) => command.prepare_payload(),
            Self::Tcp(command) => command.prepare_payload(),
        }
    }
    /// Perform only original bounded TCP admission before transferring to its worker.
    pub fn admit_callback(
        &mut self,
        notice: &mut Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    ) {
        if let Self::Tcp(command) = self {
            command.activity.record_driver_output(command.command_len);
            if let Some(sending) = command.sending.as_mut() {
                sending.admit_caller(notice);
            }
        }
    }

    /// Publish captured callback effects only after original Home loans end.
    pub fn publish_callback_effects(&mut self) {
        if let Self::Tcp(command) = self
            && let Some(sending) = command.sending.as_mut()
        {
            sending.publish_callback_effects();
        }
    }

    /// True when callback admission and effect publication already completed
    /// the entire driver command, reply, and output queue work synchronously.
    #[must_use]
    pub fn completed_synchronously(&self) -> bool {
        match self {
            Self::Udp(_) => false,
            Self::Tcp(command) => command.completed_synchronously(),
        }
    }

    /// Transfer the original admitted source to its sole dormant callback.
    ///
    /// # Errors
    /// Returns the unchanged source on payload storage refusal.
    ///
    /// # Panics
    /// Panics if the original admitted payload is missing when its callback starts.
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original driver source without allocation"
    )]
    pub fn start_after_caller_admission(
        mut self,
    ) -> Result<
        impl std::future::Future<Output = ClassicDriverCommandDisposition> + Send + 'static,
        Self,
    > {
        if self.prepare_payload().is_err() {
            return Err(self);
        }
        Ok(async move {
            match self {
                Self::Udp(command) => match command
                    .start_after_caller_admission()
                    .unwrap_or_else(|_| panic!("original payload admission precedes callback"))
                    .await
                {
                    crate::ClassicUdpCommandDisposition::Reply { result } => {
                        ClassicDriverCommandDisposition::Reply {
                            result,
                            close: None,
                            emit_closed: false,
                        }
                    }
                    crate::ClassicUdpCommandDisposition::Fatal => {
                        ClassicDriverCommandDisposition::Fatal
                    }
                },
                Self::Tcp(command) => command.run().await,
            }
        })
    }
}

#[allow(
    clippy::large_enum_variant,
    reason = "the same captured SocketInner stays in the original command without another allocation"
)]
enum TcpCommandBacking {
    Connected {
        inner: SocketInner,
        packet: PacketMode,
        timeout_ms: Option<u64>,
    },
    Listener,
}

/// Original TCP output vector, caller header and same-resource writer inputs.
#[doc(hidden)]
pub struct PreparedClassicTcpCommand {
    backing: TcpCommandBacking,
    activity: PortActivitySource,
    command: Vec<u8>,
    command_len: usize,
    outputv_windows: Option<Vec<dreamvm_term::RetainedBinaryRange>>,
    caller_tag_end: Option<usize>,
    sending: Option<PreparedClassicSocketSend>,
    failure_route: Option<ClassicTcpFailureRoute>,
}

struct ClassicTcpFailureRoute {
    deliveries: std::sync::Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    owner: dreamvm_term::Pid,
    port: dreamvm_term::Port,
    home: usize,
}

impl PreparedClassicTcpCommand {
    /// Retain this Port's original Home failure route before payload admission.
    #[must_use]
    pub fn with_driver_home(
        mut self,
        deliveries: std::sync::Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
        owner: dreamvm_term::Pid,
        port: dreamvm_term::Port,
        home: usize,
    ) -> Self {
        self.failure_route = Some(ClassicTcpFailureRoute {
            deliveries,
            owner,
            port,
            home,
        });
        self
    }

    fn caller_tag_bytes(&self) -> Option<&[u8]> {
        self.caller_tag_end.and_then(|end| self.command.get(2..end))
    }
    fn prepare_payload(&mut self) -> Result<(), ()> {
        if self.sending.is_some() {
            return Ok(());
        }
        let Some(start) = self.caller_tag_end else {
            return Ok(());
        };
        let TcpCommandBacking::Connected {
            inner,
            packet,
            timeout_ms,
            ..
        } = &self.backing
        else {
            return Ok(());
        };
        let body_len = self.command.len().checked_sub(start).ok_or(())?;
        let header = match FrameMode::from_packet_mode(packet) {
            Some(FrameMode::LenPrefix(width)) => usize::from(width),
            _ => 0,
        };
        let total_len = body_len.checked_add(header).ok_or(())?;
        let extra = header.saturating_sub(start);
        if extra > 0 {
            self.command.try_reserve(extra).map_err(|_| ())?;
        }
        let timer = if let (Some(milliseconds), Some(route)) =
            (*timeout_ms, self.failure_route.as_ref())
            && milliseconds != 0
        {
            let notice = route
                .deliveries
                .prepare_driver_failure_notice(route.owner.clone(), route.port.clone(), route.home)
                .map_err(|_| ())?;
            Some((inner.tcp_callback.prepare_send_timer(notice)?, milliseconds))
        } else {
            None
        };
        let mut payload = std::mem::take(&mut self.command);
        if header == 0 {
            if start != 0 {
                payload.copy_within(start.., 0);
                payload.truncate(body_len);
            }
        } else {
            let length = (body_len as u32).to_be_bytes();
            if start < header {
                payload.resize(total_len, 0);
                payload.copy_within(start..start + body_len, header);
            } else if start > header {
                payload.copy_within(start.., header);
                payload.truncate(total_len);
            }
            payload[..header].copy_from_slice(&length[length.len() - header..]);
        }
        let mut sending =
            PreparedClassicSocketSend::prepare(inner.clone(), payload, *timeout_ms == Some(0));
        sending.prepare_timer(timer);
        self.sending = Some(sending);
        Ok(())
    }
    async fn run(self) -> ClassicDriverCommandDisposition {
        use ClassicDriverCommandDisposition as Disposition;
        if self.caller_tag_end.is_none() {
            return Disposition::Fatal;
        }
        let result = match self.backing {
            TcpCommandBacking::Listener => Err(erly_symbols::Atom::known("enotconn")),
            TcpCommandBacking::Connected { .. } => {
                let mut sending = self.sending.expect("original TCP payload was admitted");
                let reply = sending.until_reply().await;
                let result = match reply {
                    Ok(ClassicSocketSendReply::Ready) => Ok(()),
                    Ok(ClassicSocketSendReply::Timeout) => {
                        Err(erly_symbols::Atom::known("timeout"))
                    }
                    Err(error) => Err(crate::classic_error::classic_error_atom(&error)),
                };
                if result.is_err() {
                    sending.settle_current_reply(result.clone());
                }
                if sending.has_continuation() {
                    return Disposition::ReplyAndContinue {
                        result,
                        continuation: ClassicTcpCommandContinuation(sending),
                    };
                }
                result
            }
        };
        Disposition::Reply {
            result,
            close: None,
            emit_closed: false,
        }
    }

    fn completed_synchronously(&self) -> bool {
        self.caller_tag_end.is_some()
            && matches!(self.backing, TcpCommandBacking::Connected { .. })
            && self
                .sending
                .as_ref()
                .is_some_and(PreparedClassicSocketSend::completed_synchronously)
    }
}

fn resolve_classic_tcp_source(
    resource: &ResourceRef,
) -> Option<(TcpCommandBacking, PortActivitySource)> {
    if let Ok(socket) =
        dreamvm_resources::Resource::<crate::resource::SocketState>::from_resource_ref(resource)
    {
        socket
            .with_value(|state| {
                state.classic_activity().cloned().map(|activity| {
                    (
                        TcpCommandBacking::Connected {
                            inner: state.clone_inner(),
                            packet: state.soft_opts().packet,
                            timeout_ms: state.send_timeout_ms(),
                        },
                        activity,
                    )
                })
            })
            .ok()
            .flatten()
    } else if let Ok(listener) =
        dreamvm_resources::Resource::<crate::resource::ListenerState>::from_resource_ref(resource)
    {
        listener
            .with_value(|state| {
                state
                    .classic_activity()
                    .cloned()
                    .map(|activity| (TcpCommandBacking::Listener, activity))
            })
            .ok()
            .flatten()
    } else {
        None
    }
}

/// Capture only the exact same backing already borrowed by the canonical table.
/// No write, stats mutation, registry lookup or caller attribution occurs here.
///
/// # Errors
/// Returns the original byte vector if this is not the qualified classic TCP source.
#[doc(hidden)]
#[allow(
    clippy::result_large_err,
    reason = "refusal retains original driver bytes"
)]
pub fn prepare_classic_tcp_command(
    resource: &ResourceRef,
    command: Vec<u8>,
    outputv_windows: Vec<dreamvm_term::RetainedBinaryRange>,
) -> Result<PreparedClassicTcpCommand, (Vec<u8>, Vec<dreamvm_term::RetainedBinaryRange>)> {
    let length = outputv_windows.iter().try_fold(0usize, |total, range| {
        if range.bytes().is_empty() || !range.bit_len().is_multiple_of(8) {
            return None;
        }
        total.checked_add(range.bytes().len())
    });
    if length != Some(command.len()) {
        return Err((command, outputv_windows));
    }
    let Some((backing, activity)) = resolve_classic_tcp_source(resource) else {
        return Err((command, outputv_windows));
    };
    let caller_tag_end = command.get(..2).and_then(|bytes| {
        let length = usize::from(u16::from_be_bytes([bytes[0], bytes[1]]));
        length.checked_add(2).filter(|end| *end <= command.len())
    });
    let command_len = command.len();
    Ok(PreparedClassicTcpCommand {
        backing,
        activity,
        command,
        command_len,
        outputv_windows: Some(outputv_windows),
        caller_tag_end,
        sending: None,
        failure_route: None,
    })
}

/// Capture the same classic TCP source without retaining traced `outputv`
/// windows when no port-trace session is active.
///
/// # Errors
/// Returns the original byte vector if this is not the qualified classic TCP source.
#[doc(hidden)]
pub fn prepare_classic_tcp_command_untraced(
    resource: &ResourceRef,
    command: Vec<u8>,
) -> Result<PreparedClassicTcpCommand, Vec<u8>> {
    let Some((backing, activity)) = resolve_classic_tcp_source(resource) else {
        return Err(command);
    };
    let caller_tag_end = command.get(..2).and_then(|bytes| {
        let length = usize::from(u16::from_be_bytes([bytes[0], bytes[1]]));
        length.checked_add(2).filter(|end| *end <= command.len())
    });
    let command_len = command.len();
    Ok(PreparedClassicTcpCommand {
        backing,
        activity,
        command,
        command_len,
        outputv_windows: None,
        caller_tag_end,
        sending: None,
        failure_route: None,
    })
}
