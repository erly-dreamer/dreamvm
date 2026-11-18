//! Port io commands: owned, RAM, tracer and inet control staging, data-set, and bind replies.

use super::*;

/// The original OS-port busy decision before command data is decoded.
#[doc(hidden)]
pub enum SelectedPortSendBusyAdmission {
    /// The command may continue under this one non-busy snapshot.
    NotBusy,
    /// The original nosuspend policy refuses the unsent command.
    NoSuspend,
    /// No output is accepted; the caller retries after this drain notification.
    Drain(crate::SelectedPortBusyDrain),
}

/// Original busy observation reserved before the caller installs its drain wait.
#[doc(hidden)]
#[must_use = "commit only after the original busy caller is parked"]
pub struct PreparedPortBusySuspend<'table> {
    table: &'table mut PortTable,
    caller: DreamPid,
    port: DreamPort,
}

impl PreparedPortBusySuspend<'_> {
    /// Append to the existing monitor FIFO after the exact park is published.
    pub fn commit(self) {
        self.table.record_busy_suspend(self.caller, self.port);
    }
}

/// Borrowing selected OS-port command with a dormant host worker.
#[doc(hidden)]
#[must_use = "a prepared port command must install its trap or retire"]
pub struct PreparedPortCommand<'table> {
    pub(super) table: &'table mut PortTable,
    pub(super) port: DreamPort,
    pub(super) attributed: Option<DreamPid>,
    pub(super) suspended: bool,
    pub(super) write: crate::port::PreparedSelectedPortWrite,
}

/// Original dormant OS command after its table borrow is released.
#[doc(hidden)]
#[must_use = "the original command must commit once or retire after loans"]
pub struct PreparedOwnedPortCommand {
    pub(super) port: DreamPort,
    pub(super) attributed: Option<DreamPid>,
    pub(super) suspended: bool,
    pub(super) write: PreparedOwnedPortWrite,
}

impl PreparedOwnedPortCommand {
    /// Borrow the original full Port identity retained by this command.
    #[must_use]
    pub fn port(&self) -> &DreamPort {
        &self.port
    }

    /// Withdraw the original completion before releasing its dormant worker.
    ///
    /// # Panics
    /// Panics if the original completion was already withdrawn.
    pub fn take_trap(&mut self) -> Option<dreamvm_error::TrapFuture> {
        match &mut self.write {
            PreparedOwnedPortWrite::Awaited(write) => Some(write.take_trap()),
            PreparedOwnedPortWrite::Accepted(_) => None,
        }
    }

    /// Preserve the single original busy snapshot.
    #[must_use]
    pub fn suspended(&self) -> bool {
        self.suspended
    }

    /// Release the original admitted worker against its unchanged Home table.
    pub fn commit(self, table: &mut PortTable) -> (bool, SelectedPortRetirement) {
        let Self {
            port,
            attributed,
            suspended,
            write,
        } = self;
        if suspended && let Some(pid) = attributed {
            table.record_busy_suspend(pid, port);
        }
        match write {
            PreparedOwnedPortWrite::Awaited(write) => (true, write.commit()),
            PreparedOwnedPortWrite::Accepted(write) => {
                let outcome = write.commit_contained();
                let delivered = outcome.delivered;
                (delivered, SelectedPortRetirement::accepted_command(outcome))
            }
        }
    }

    /// Retire the dormant original command outside table and resident loans.
    ///
    /// # Errors
    /// Returns the original contained source-retirement incident.
    pub fn retire(self) -> std::thread::Result<()> {
        let Self {
            port: _,
            attributed: _,
            suspended: _,
            write,
        } = self;
        match write {
            PreparedOwnedPortWrite::Awaited(write) => write.retire(),
            PreparedOwnedPortWrite::Accepted(write) => write.retire(),
        }
    }
}

pub(super) enum PreparedOwnedPortWrite {
    Awaited(crate::port::PreparedSelectedPortWrite),
    Accepted(crate::port::PreparedSelectedTraceOsWrite),
}

/// Actual installed flat output callback, retained on its original Home request.
#[doc(hidden)]
#[must_use = "the admitted flat callback must execute or retire"]
pub enum SelectedFlatPortCommandDriver {
    /// One operation-admitted cold source seat, never an inline dormant worker.
    Os(Vec<PreparedOwnedPortCommand>),
    /// Original RAM driver input; decode follows RECEIVE.
    Ram,
    /// Original OS callback rejects its packet width without accepting bytes.
    PacketOverflow,
    /// Original IP or file tracer input; framing follows RECEIVE.
    Tracer,
}

impl SelectedFlatPortCommandDriver {
    /// Retire an unexecuted callback outside all runtime loans.
    ///
    /// # Errors
    /// Returns the original OS preparation's contained retirement incident.
    pub fn retire(self) -> std::thread::Result<()> {
        match self {
            Self::Os(mut commands) => {
                let mut incident = None;
                for command in commands.drain(..) {
                    PortTable::retain_first_incident(&mut incident, command.retire());
                }
                incident.map_or(Ok(()), Err)
            }
            Self::Ram | Self::Tracer | Self::PacketOverflow => Ok(()),
        }
    }
}

/// Borrowing selected RAM-file command with every reply allocation complete.
#[doc(hidden)]
#[must_use = "a prepared RAM-file port command must commit or release its table borrow"]
pub struct PreparedPortRamCommand<'table, 'command> {
    pub(super) table: &'table mut PortTable,
    pub(super) port_id: u64,
    pub(super) command: Option<crate::ram_file::PreparedRamFileCommand<'command>>,
    pub(super) profile_activity: Arc<crate::profile_activity::PortActivityToken>,
    pub(super) io_accounting: Arc<IoAccounting>,
    pub(super) pending_messages: Arc<AtomicUsize>,
    pub(super) payload_len: usize,
}

pub(super) enum PreparedTracerFrame {
    Ip(crate::ip_tracer::PreparedEncodedIpTrace),
    File(Vec<u8>),
}

/// Allocation-complete immediate IP or file tracer output callback.
#[doc(hidden)]
#[must_use = "install the command return before committing the tracer callback"]
pub struct PreparedPortTracerCommand {
    pub(super) port_id: u64,
    pub(super) frame: PreparedTracerFrame,
    pub(super) profile_activity: Arc<crate::profile_activity::PortActivityToken>,
    pub(super) payload_len: usize,
}

impl PreparedPortTracerCommand {
    /// Return the exact unexecuted frame and observer outside its caller's loans.
    pub fn into_retirement(self) -> SelectedPortRetirement {
        let Self {
            frame,
            profile_activity,
            port_id: _,
            payload_len: _,
        } = self;
        SelectedPortRetirement::callback_sources(Some(frame), profile_activity, None, None)
    }

    /// Run observer and actual output independently; return all retired sources.
    ///
    /// The caller retires the returned owner after its table and heap loans end.
    #[doc(hidden)]
    pub fn commit(self, table: &mut PortTable) -> (bool, SelectedPortRetirement) {
        let Self {
            port_id,
            frame,
            profile_activity,
            payload_len,
        } = self;
        if !table.ip_tracers.contains_key(&port_id)
            && !table
                .ports
                .get(&port_id)
                .is_some_and(|p| p.file_tracer_is_live())
        {
            return (
                false,
                SelectedPortRetirement::callback_sources(Some(frame), profile_activity, None, None),
            );
        }
        let activation =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| profile_activity.activate()));
        let (captured, incident) = match activation {
            Ok(captured) => (captured, None),
            Err(incident) => (profile_activity.captured_activation(), Some(incident)),
        };
        let callback = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match frame {
            PreparedTracerFrame::Ip(frame) => {
                let (tracer, _, _, _) = table
                    .ip_tracers
                    .get_mut(&port_id)
                    .expect("the original prepared IP row remains installed");
                let _ = frame.commit(tracer);
                table.io_accounting.record_output(payload_len);
            }
            PreparedTracerFrame::File(payload) => {
                table
                    .ports
                    .get_mut(&port_id)
                    .expect("original file driver")
                    .write_file_trace(&payload);
            }
        }))
        .err();
        (
            captured,
            SelectedPortRetirement::callback_sources(None, profile_activity, incident, callback),
        )
    }
}

/// Read-only linked tracer control with callback activity already reserved.
///
/// The table borrow keeps the live driver in place until reply installation.
/// IP `$p` returns a binary; file `$f` returns a byte list.
#[doc(hidden)]
#[must_use = "install the reply before committing its driver callback"]
pub struct PreparedTracerPortControl<'table> {
    pub(super) _table_borrow: std::marker::PhantomData<&'table PortTable>,
    pub(super) reply: [u8; 3],
    pub(super) reply_len: usize,
    pub(super) binary_reply: bool,
    pub(super) profile_activity: Arc<crate::profile_activity::PortActivityToken>,
}

impl PreparedTracerPortControl<'_> {
    /// Withdraw the original callback activity for guard-free observation.
    #[doc(hidden)]
    pub fn into_profile_activity(self) -> Arc<crate::profile_activity::PortActivityToken> {
        self.profile_activity
    }

    /// OTP's IP `$p` bytes `<<0, ListenPort:16>>`, or file `$f` byte `[0]`.
    #[must_use]
    pub fn reply_bytes(&self) -> &[u8] {
        &self.reply[..self.reply_len]
    }

    /// Whether the original driver sets PORT_CONTROL_FLAG_BINARY.
    #[must_use]
    pub fn binary_reply(&self) -> bool {
        self.binary_reply
    }

    /// Record the immediate driver callback after reply installation.
    pub fn commit(self) -> bool {
        self.profile_activity.activate()
    }
}

/// Source-free reply and optional unpublished effect for an inet control.
///
/// The scheduler must build and arm the reply before calling `commit`. A
/// dropped transaction closes any candidate socket and leaves the linked
/// driver unopened, so a refused destination build can retry this call.
#[doc(hidden)]
#[must_use = "install the reply before committing its driver effect"]
pub struct PreparedInetPortControl<'table> {
    pub(super) reply: Vec<u8>,
    pub(super) effect: PreparedInetPortControlEffect<'table>,
    pub(super) profile_activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
}

pub(super) enum PreparedInetPortControlEffect<'table> {
    None,
    Open(PreparedInetDriverOpen<'table>),
    Setopts {
        options: PreparedInetDriverSetopts<'table>,
        notices: Vec<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    },
}

impl PreparedInetPortControl<'_> {
    /// Withdraw the admitted reply bytes without committing the driver effect.
    ///
    /// Leaves this guard's reply empty while retaining its effect and callback
    /// activity. Install the reply before committing the original guard; dropping
    /// the guard still abandons its unpublished effect.
    #[doc(hidden)]
    pub fn take_reply(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.reply)
    }

    /// Retain the original activity outside the borrowing driver commit.
    #[doc(hidden)]
    pub fn take_profile_activity(
        &mut self,
    ) -> Option<Arc<crate::profile_activity::PortActivityToken>> {
        self.profile_activity.take()
    }

    /// Exact `port_control/3` reply bytes, including the OTP status byte.
    #[must_use]
    pub fn reply_bytes(&self) -> &[u8] {
        &self.reply
    }

    /// Publish the previously prepared socket after destination installation.
    /// Returns whether this callback captured a runnable-port profile edge.
    pub fn commit(self) -> bool {
        let captured = self
            .profile_activity
            .as_ref()
            .is_some_and(|activity| activity.activate());
        match self.effect {
            PreparedInetPortControlEffect::None => {}
            PreparedInetPortControlEffect::Open(open) => open.commit(),
            PreparedInetPortControlEffect::Setopts { options, notices } => {
                options.commit();
                for notice in notices {
                    notice.commit();
                }
            }
        }
        captured
    }
}

/// Runnable-port activity reserved for an admitted one-shot inet callback.
///
/// BIND and LISTEN retain their reply separately because a host syscall runs
/// only after the scheduler installs a saved-result trap. Dropping this guard
/// before that admission records no event.
#[doc(hidden)]
#[must_use = "commit the admitted inet callback or release its reservation"]
pub struct PreparedInetPortActivity {
    pub(super) profile_activity: Arc<crate::profile_activity::PortActivityToken>,
}

impl PreparedInetPortActivity {
    /// Withdraw original admitted activity before an independent host callback.
    #[doc(hidden)]
    pub fn into_profile_activity(self) -> Arc<crate::profile_activity::PortActivityToken> {
        self.profile_activity
    }

    /// Start the admitted callback after its reply terminal is installed.
    pub fn start(self) -> ActiveInetPortActivity {
        let captured = self.profile_activity.activate();
        ActiveInetPortActivity {
            profile_activity: self.profile_activity,
            captured,
        }
    }
}

/// An inet callback whose active edge has been published.
#[doc(hidden)]
#[must_use = "finish the callback after its host effect or private reply"]
pub struct ActiveInetPortActivity {
    profile_activity: Arc<crate::profile_activity::PortActivityToken>,
    captured: bool,
}

impl ActiveInetPortActivity {
    /// Publish the matching inactive edge and report whether activity was
    /// captured for scheduler backpressure.
    pub fn finish(self) -> bool {
        let captured = self.captured;
        drop(self.profile_activity);
        captured
    }
}

pub(super) fn selected_inet_control_reply(
    error: Option<InetDriverOpenError>,
) -> Result<Vec<u8>, crate::ResidentPortControlError> {
    let name = match &error {
        None => None,
        Some(InetDriverOpenError::BadSequence) => Some("exbadseq"),
        Some(InetDriverOpenError::Invalid) => Some("einval"),
        Some(InetDriverOpenError::UnsupportedFamily) => Some("eafnosupport"),
        Some(InetDriverOpenError::UnsupportedProtocol) => Some("eprotonosupport"),
        Some(InetDriverOpenError::Host(error)) => {
            error.raw_os_error().and_then(crate::errno::errno_name)
        }
        Some(InetDriverOpenError::ResourceLimit) => {
            return Err(crate::ResidentPortControlError::SystemLimit);
        }
    };
    let fallback = match &error {
        Some(InetDriverOpenError::Host(error)) if name.is_none() => error.raw_os_error(),
        _ => None,
    };
    let mut digits = [0u8; 11];
    let mut digit_start = digits.len();
    if let Some(code) = fallback {
        let mut magnitude = code.unsigned_abs();
        loop {
            digit_start -= 1;
            digits[digit_start] = b'0' + (magnitude % 10) as u8;
            magnitude /= 10;
            if magnitude == 0 {
                break;
            }
        }
        if code < 0 {
            digit_start -= 1;
            digits[digit_start] = b'-';
        }
    }
    let suffix_len = if error.is_none() {
        0
    } else {
        name.map_or_else(
            || {
                if fallback.is_some() {
                    6 + digits.len() - digit_start
                } else {
                    3
                }
            },
            str::len,
        )
    };
    let mut reply = Vec::new();
    reply
        .try_reserve_exact(1 + suffix_len)
        .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
    reply.push(if error.is_some() { 0 } else { 1 });
    if let Some(name) = name {
        reply.extend_from_slice(name.as_bytes());
    } else if fallback.is_some() {
        reply.extend_from_slice(b"errno_");
        reply.extend_from_slice(&digits[digit_start..]);
    } else if error.is_some() {
        reply.extend_from_slice(b"eio");
    }
    Ok(reply)
}

/// Private bind reply retained without allocation after a one-shot host bind.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectedInetBindReply {
    bytes: [u8; 32],
    len: u8,
}

impl SelectedInetBindReply {
    /// Encode the exact OTP private reply without allocating after `bind(2)`.
    #[must_use]
    pub fn from_result(result: Result<u16, InetDriverBindError>) -> Self {
        let mut reply = Self {
            bytes: [0; 32],
            len: 1,
        };
        match result {
            Ok(port) => {
                reply.bytes[0] = 1;
                reply.append(&port.to_be_bytes());
            }
            Err(error) => {
                let name = match &error {
                    InetDriverBindError::BadPort => Some("exbadport"),
                    InetDriverBindError::Invalid => Some("einval"),
                    InetDriverBindError::UnsupportedFamily => Some("eafnosupport"),
                    InetDriverBindError::Host(error) => {
                        error.raw_os_error().and_then(crate::errno::errno_name)
                    }
                };
                if let Some(name) = name {
                    reply.append(name.as_bytes());
                } else if let InetDriverBindError::Host(error) = error {
                    if let Some(code) = error.raw_os_error() {
                        reply.append(b"errno_");
                        let mut digits = [0u8; 11];
                        let mut start = digits.len();
                        let mut magnitude = code.unsigned_abs();
                        loop {
                            start -= 1;
                            digits[start] = b'0' + (magnitude % 10) as u8;
                            magnitude /= 10;
                            if magnitude == 0 {
                                break;
                            }
                        }
                        if code < 0 {
                            start -= 1;
                            digits[start] = b'-';
                        }
                        reply.append(&digits[start..]);
                    } else {
                        reply.append(b"eio");
                    }
                }
            }
        }
        reply
    }

    fn append(&mut self, bytes: &[u8]) {
        let start = usize::from(self.len);
        let end = start + bytes.len();
        assert!(
            end <= self.bytes.len(),
            "OTP bind reply exceeds fixed capacity"
        );
        self.bytes[start..end].copy_from_slice(bytes);
        self.len = end as u8;
    }

    /// Return the complete private control reply, including its status byte.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

/// Build OTP's private bind reply after an admitted one-shot host bind.
///
/// This only encodes a typed result. It never calls `bind(2)` and must not
/// cause the scheduler to repeat that effect after a destination refusal.
#[doc(hidden)]
pub fn selected_inet_bind_reply(
    result: Result<u16, InetDriverBindError>,
) -> Result<Vec<u8>, crate::ResidentPortControlError> {
    let fixed = SelectedInetBindReply::from_result(result);
    let mut reply = Vec::new();
    reply
        .try_reserve_exact(fixed.as_bytes().len())
        .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
    reply.extend_from_slice(fixed.as_bytes());
    Ok(reply)
}

/// Original admitted RAM callback after releasing its preparation table loan.
#[doc(hidden)]
#[must_use = "the original RAM callback must execute or retire"]
pub struct PreparedPortRamCallback<'command> {
    port: DreamPort,
    home: usize,
    command: Option<crate::ram_file::PreparedRamFileCommand<'command>>,
    profile_activity: Arc<crate::profile_activity::PortActivityToken>,
    io_accounting: Arc<IoAccounting>,
    pending_messages: Arc<AtomicUsize>,
    payload_len: usize,
}

impl PreparedPortRamCallback<'_> {
    /// Capture the original observer outside table and resident loans.
    ///
    /// # Errors
    /// Returns the original observer incident without consuming the callback.
    pub fn activate(&self) -> std::thread::Result<bool> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.profile_activity.activate()
        }))
    }

    /// Mutate the preadmitted file without invoking or dropping its observer.
    ///
    /// # Panics
    /// Panics if the original Home or qualified installed RAM seat changes.
    pub fn commit_body(self, table: &mut PortTable) -> SelectedPortRetirement {
        let Self {
            port,
            home,
            command,
            profile_activity,
            io_accounting,
            pending_messages,
            payload_len,
        } = self;
        assert_eq!(
            table.original_home(),
            home,
            "original RAM callback keeps its Home"
        );
        let port_id = table
            .require_local_port(&port)
            .expect("original RAM callback keeps its VM");
        assert!(
            table.port_exists(port_id),
            "original RAM callback keeps its installed seat"
        );
        let callback = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            io_accounting.record_output(payload_len);
            if let Some(command) = command {
                let (file, _, _) = table
                    .ram_files
                    .get_mut(&port_id)
                    .expect("original admitted RAM driver remains installed");
                command.commit(file);
                pending_messages.fetch_add(1, Ordering::Release);
            }
        }))
        .err();
        SelectedPortRetirement::callback_sources(None, profile_activity, None, callback)
    }
}

impl<'command> PreparedPortRamCommand<'_, 'command> {
    /// Release the table loan while retaining the exact admitted callback.
    ///
    /// # Panics
    /// Panics if the supplied Port is not this original prepared table seat.
    pub fn into_callback(self, port: &DreamPort) -> PreparedPortRamCallback<'command> {
        let Self {
            table,
            port_id,
            command,
            profile_activity,
            io_accounting,
            pending_messages,
            payload_len,
        } = self;
        assert_eq!(
            table.require_local_port(port),
            Ok(port_id),
            "original RAM seat identity"
        );
        PreparedPortRamCallback {
            port: port.clone(),
            home: table.original_home(),
            command,
            profile_activity,
            io_accounting,
            pending_messages,
            payload_len,
        }
    }

    /// Release unpublished byte-only RAM scratch and retain its observer source.
    pub fn into_retirement(self) -> SelectedPortRetirement {
        let Self {
            table: _,
            port_id: _,
            command: _,
            profile_activity,
            io_accounting: _,
            pending_messages: _,
            payload_len: _,
        } = self;
        SelectedPortRetirement::callback_sources(None, profile_activity, None, None)
    }

    /// Lend only trace publication while preserving the prepared file state.
    pub fn trace_commit_authority(&mut self) -> SelectedTracePortCommit<'_> {
        SelectedTracePortCommit { table: self.table }
    }

    /// Run observer and actual mutation independently; return all retired sources.
    ///
    /// The caller retires the returned owner after its table and heap loans end.
    #[doc(hidden)]
    pub fn commit(self) -> (bool, SelectedPortRetirement) {
        let Self {
            table,
            port_id,
            command,
            profile_activity,
            io_accounting,
            pending_messages,
            payload_len,
        } = self;
        let activation =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| profile_activity.activate()));
        let (captured, incident) = match activation {
            Ok(captured) => (captured, None),
            Err(incident) => (profile_activity.captured_activation(), Some(incident)),
        };
        let callback = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            io_accounting.record_output(payload_len);
            if let Some(command) = command {
                let (file, _, _) = table
                    .ram_files
                    .get_mut(&port_id)
                    .expect("original prepared RAM driver remains installed");
                command.commit(file);
                pending_messages.fetch_add(1, Ordering::Release);
            }
        }))
        .err();
        (
            captured,
            SelectedPortRetirement::callback_sources(None, profile_activity, incident, callback),
        )
    }
}

impl PreparedPortCommand<'_> {
    /// Release the table loan while retaining the original unexecuted command.
    pub fn into_retirement(self) -> SelectedPortRetirement {
        let Self {
            table: _,
            port: _,
            attributed: _,
            suspended: _,
            write,
        } = self;
        SelectedPortRetirement {
            driver_retirement: Some(SelectedPortDriverRetirement::DormantCommand(write)),
            closing_name_route: None,
            port_data: None,
            classic_resource: None,
            close_incident: None,
            observer_incident: None,
            observer_activity: None,
        }
    }

    /// Move the original dormant write and busy snapshot out of its table loan.
    pub fn into_owned(self) -> PreparedOwnedPortCommand {
        let Self {
            table: _,
            port,
            attributed,
            suspended,
            write,
        } = self;
        PreparedOwnedPortCommand {
            port,
            attributed,
            suspended,
            write: PreparedOwnedPortWrite::Awaited(write),
        }
    }

    /// Lend only trace publication before releasing the dormant worker.
    pub fn trace_commit_authority(&mut self) -> SelectedTracePortCommit<'_> {
        SelectedTracePortCommit { table: self.table }
    }

    /// Withdraw the exact destination-scoped completion before commit.
    pub fn take_trap(&mut self) -> dreamvm_error::TrapFuture {
        self.write.take_trap()
    }

    /// Withdraw the same dormant write trap mapped to a lexical send return.
    pub fn take_return_trap(
        &mut self,
        return_value: crate::SelectedPortWriteReturn,
    ) -> dreamvm_error::TrapFuture {
        self.write.take_return_trap(return_value)
    }

    /// Whether OTP's single busy snapshot requires a sender suspension row.
    #[must_use]
    pub fn suspended(&self) -> bool {
        self.suspended
    }

    /// Publish table accounting and release the already-admitted host worker.
    pub fn commit(self) -> SelectedPortRetirement {
        let Self {
            table,
            port,
            attributed,
            suspended,
            write,
        } = self;
        PreparedOwnedPortCommand {
            port,
            attributed,
            suspended,
            write: PreparedOwnedPortWrite::Awaited(write),
        }
        .commit(table)
        .1
    }
}

/// Selected command preparation while the exact table remains borrowed.
#[doc(hidden)]
#[must_use = "a selected port command preparation owns its decoded bytes"]
pub enum SelectedPortCommandPreparation<'table> {
    /// `nosuspend` observed the one pre-command busy snapshot.
    Busy,
    /// One OS-port command is fully admitted but remains dormant.
    Prepared(PreparedPortCommand<'table>),
    /// One linked IP tracer callback is admitted without a worker.
    Tracer(PreparedPortTracerCommand),
}

/// Allocation-complete selected opaque-data replacement.
#[doc(hidden)]
#[must_use = "a prepared port-data write must commit or return its exact source"]
pub struct PreparedPortDataSet<'table> {
    pub(super) table: &'table mut PortTable,
    pub(super) port_id: u64,
    pub(super) source: OwnedTerm,
}

impl PreparedPortDataSet<'_> {
    /// Recover the exact unpublished source and release table authority.
    pub fn into_source(self) -> OwnedTerm {
        self.source
    }

    /// Install the exact source and return the displaced owner for contained
    /// retirement after table authority is restored.
    pub fn commit(self) -> SelectedPortDataUpdate {
        let Self {
            table,
            port_id,
            source,
        } = self;
        let previous = table.port_data.insert(port_id, source);
        SelectedPortDataUpdate { previous }
    }
}

/// Selected preparation of one opaque-data replacement.
#[doc(hidden)]
#[must_use = "a selected port-data preparation retains its exact source"]
pub enum SelectedPortDataPreparation<'table> {
    /// The local port is already absent and no table state changed.
    Missing(OwnedTerm),
    /// The live table slot and its exact source are allocation-complete.
    Prepared(PreparedPortDataSet<'table>),
}

/// Selected result of replacing one live port's opaque data owner.
#[doc(hidden)]
#[must_use = "the displaced selected port-data owner must retire under containment"]
pub struct SelectedPortDataUpdate {
    pub(super) previous: Option<OwnedTerm>,
}

impl SelectedPortDataUpdate {
    /// Retire the displaced immutable owner outside port-table authority.
    ///
    /// # Errors
    ///
    /// Returns a contained panic payload if the displaced owner's drop panics.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.previous)))
    }
}

/// Selected outcome of one opaque port-data write attempt.
#[doc(hidden)]
#[must_use = "the exact selected port-data source must remain owned"]
pub enum SelectedPortDataSet {
    /// The local port is already absent; no table mutation occurred.
    Missing(OwnedTerm),
    /// The new owner is installed and the displaced owner must retire.
    Stored(SelectedPortDataUpdate),
}

/// Selected snapshot of one live port's opaque data slot.
#[doc(hidden)]
pub enum SelectedPortDataSnapshot {
    /// No value was installed, so the caller builds scalar `undefined`.
    Undefined,
    /// Exact immutable value retained independently of the table borrow.
    Value(OwnedTerm),
}

impl PortTable {
    /// Borrow the selected busy-port event FIFO for prepared publication.
    #[doc(hidden)]
    pub fn guard_busy_suspends(&mut self) -> GuardedBusyPortSuspends<'_> {
        GuardedBusyPortSuspends {
            pending: &mut self.busy_suspends,
        }
    }

    /// Observe the actual installed control callback family before RECEIVE.
    /// No driver operation or reply decoding occurs at this boundary.
    #[doc(hidden)]
    pub fn selected_control_callback_available(
        &self,
        port: &DreamPort,
    ) -> Result<bool, PortIdentityError> {
        let id = self.require_local_port(port)?;
        Ok(self.port_exists(id)
            && (self.ip_tracers.contains_key(&id)
                || self
                    .ports
                    .get(&id)
                    .is_some_and(|port| port.file_tracer_is_live())
                || self.inet_drivers.contains_key(&id)
                || self.classic_ports.contains_key(&id)))
    }

    /// Prepare one selected `port_get_data/1` destination build input.
    #[doc(hidden)]
    pub fn selected_port_data_plan(
        &self,
        port: &DreamPort,
    ) -> Result<Option<crate::ResidentPortBuildPlan>, PortIdentityError> {
        Ok(self
            .get_port_data_owned(port)?
            .map(crate::ResidentPortBuildPlan::Data))
    }

    /// Write selected bytes through the decoded default command policy.
    #[doc(hidden)]
    pub fn write(
        &mut self,
        port: &DreamPort,
        data: &[u8],
    ) -> Result<PortWrite, crate::SelectedPortWriteError> {
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(data.len())
            .map_err(|_| crate::SelectedPortWriteError::SystemLimit)?;
        owned.extend_from_slice(data);
        match self.write_owned_command_policy(
            port,
            owned,
            crate::ResidentPortCommandPolicy::default(),
        ) {
            Ok(crate::ResidentPortCommandAdmission::Write(write)) => Ok(write),
            Ok(crate::ResidentPortCommandAdmission::Busy) => {
                unreachable!("the default selected command policy parks on busy")
            }
            Err(crate::ResidentPortCommandError::Badarg)
            | Err(crate::ResidentPortCommandError::Notsup) => {
                Err(crate::SelectedPortWriteError::Badarg)
            }
            Err(crate::ResidentPortCommandError::SystemLimit) => {
                Err(crate::SelectedPortWriteError::SystemLimit)
            }
        }
    }

    /// Apply one decoded selected command policy with a single busy read.
    ///
    /// `force` rejects every current DREAM driver as `notsup`. `nosuspend`
    /// returns `Busy` without framing or accounting bytes when the sole busy
    /// snapshot is set. An ordinary busy command reserves its system-monitor
    /// event before the driver accepts the payload, then passes that same
    /// snapshot into the asynchronous write.
    #[doc(hidden)]
    pub fn write_owned_command_policy(
        &mut self,
        port: &DreamPort,
        data: Vec<u8>,
        policy: crate::ResidentPortCommandPolicy,
    ) -> Result<crate::ResidentPortCommandAdmission, crate::ResidentPortCommandError> {
        let map_error = |error: crate::SelectedPortWriteError| match error {
            crate::SelectedPortWriteError::Badarg => crate::ResidentPortCommandError::Badarg,
            crate::SelectedPortWriteError::SystemLimit => {
                crate::ResidentPortCommandError::SystemLimit
            }
        };
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortCommandError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortCommandError::Badarg);
        }
        if policy.force {
            return Err(crate::ResidentPortCommandError::Notsup);
        }
        if let Some((ram, _, _)) = self.ram_files.get_mut(&port_id) {
            let prepared = ram.prepare_command(&data).map_err(
                |crate::ram_file::RamFilePrepareError::Storage| {
                    crate::ResidentPortCommandError::SystemLimit
                },
            )?;
            self.io_accounting.record_output(data.len());
            if let Some(prepared) = prepared {
                prepared.commit(ram);
                self.pending_messages.fetch_add(1, Ordering::Release);
            }
            return Ok(crate::ResidentPortCommandAdmission::Write(PortWrite {
                outcome: crate::SelectedPortWriteOutcome::Command(
                    dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(
                        crate::PortWriteCompletion::Success,
                    ),
                ),
                suspended: false,
            }));
        }
        let Some(already_busy) = self.ports.get(&port_id).map(Port::selected_busy_snapshot) else {
            return Err(crate::ResidentPortCommandError::Badarg);
        };
        if policy.nosuspend && already_busy {
            return Ok(crate::ResidentPortCommandAdmission::Busy);
        }
        let current_pid = dreamvm_resources::async_bif::current_pid();
        if already_busy {
            self.reserve_selected_busy_suspend(current_pid.is_some())
                .map_err(map_error)?;
        }
        let port = self
            .ports
            .get_mut(&port_id)
            .expect("the selected command retains the exact live OS port");
        let port_identity = port.id.clone();
        let write = port
            .write_owned_with_busy_snapshot(data, already_busy)
            .map_err(map_error)?;
        if write.suspended
            && let Some(pid) = current_pid
        {
            self.record_busy_suspend(pid, port_identity);
        }
        Ok(crate::ResidentPortCommandAdmission::Write(write))
    }

    /// Resolve the original canonical UDP reply route without a provider lookup.
    #[doc(hidden)]
    pub fn classic_datagram_delivery_route(
        &self,
        port: &DreamPort,
    ) -> Result<
        Option<Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>>,
        PortIdentityError,
    > {
        let id = self.require_local_port(port)?;
        Ok(match self.classic_ports.get(&id) {
            Some(ClassicPortSeat::Live { resource, .. }) => resource.datagram_delivery_route(),
            _ => None,
        })
    }

    /// Prepare the original canonical UDP command without a host effect.
    /// This borrows only the table's same-resource Live seat. The caller must
    /// decode and qualify the reference, admit its reply notice and activity,
    /// and retain the original bytes across every pre-effect refusal.
    ///
    /// # Errors
    /// Returns the original command with a scalar refusal before any effect.
    #[doc(hidden)]
    pub fn prepare_classic_datagram_command_owned(
        &self,
        port: &DreamPort,
        data: Vec<u8>,
    ) -> Result<
        dreamvm_bif_inet::PreparedClassicUdpCommand,
        (crate::ResidentPortCommandError, Vec<u8>),
    > {
        let id = match self.require_local_port(port) {
            Ok(id) => id,
            Err(_) => return Err((crate::ResidentPortCommandError::Badarg, data)),
        };
        let Some(ClassicPortSeat::Live { resource, .. }) = self.classic_ports.get(&id) else {
            return Err((crate::ResidentPortCommandError::Badarg, data));
        };
        dreamvm_bif_inet::prepare_classic_udp_command(resource, data)
            .map_err(|data| (crate::ResidentPortCommandError::Badarg, data))
    }

    /// Prepare the exact classic callback input from its original qualified
    /// iodata. UDP uses flat bytes; TCP preserves the actual outputv windows.
    /// Pending and unrelated driver rows never enter this callback source.
    ///
    /// # Errors
    /// Returns semantic or storage refusal before any callback effect. The
    /// Home caller retains the same original owned source for retry.
    #[doc(hidden)]
    pub fn prepare_classic_driver_command_owned(
        &self,
        port: &DreamPort,
        data: dreamvm_term::OwnedTerm,
    ) -> Result<dreamvm_bif_inet::PreparedClassicDriverCommand, crate::ResidentPortCallError> {
        self.prepare_classic_driver_command_owned_with_trace(port, data, true)
    }

    /// Prepare the same classic driver command, skipping `outputv` window
    /// retention when no port-trace session is active.
    ///
    /// # Errors
    /// Returns semantic or storage refusal before any callback effect.
    #[doc(hidden)]
    pub fn prepare_classic_driver_command_owned_with_trace(
        &self,
        port: &DreamPort,
        data: dreamvm_term::OwnedTerm,
        retain_windows: bool,
    ) -> Result<dreamvm_bif_inet::PreparedClassicDriverCommand, crate::ResidentPortCallError> {
        use crate::ResidentPortCallError as Error;
        let id = self.require_local_port(port).map_err(|_| Error::Badarg)?;
        let Some(ClassicPortSeat::Live { resource, .. }) = self.classic_ports.get(&id) else {
            return Err(Error::Badarg);
        };
        let source = resource.as_resource_ref();
        if resource.datagram_delivery_route().is_some() {
            let bytes = crate::decode_owned_port_iodata(data)?;
            dreamvm_bif_inet::prepare_classic_udp_command(resource, bytes)
                .map(dreamvm_bif_inet::PreparedClassicDriverCommand::from)
                .map_err(|_| Error::Badarg)
        } else if retain_windows {
            let vector = crate::decode_owned_port_output_vector(data)?;
            let owner = resource.owner().ok_or(Error::Badarg)?;
            dreamvm_bif_inet::prepare_classic_tcp_command(&source, vector.bytes, vector.windows)
                .map(|command| {
                    command.with_driver_home(
                        resource.delivery_registry(),
                        owner,
                        port.clone(),
                        self.original_home(),
                    )
                })
                .map(dreamvm_bif_inet::PreparedClassicDriverCommand::from)
                .map_err(|_| Error::Badarg)
        } else {
            let bytes = crate::decode_owned_port_output_bytes(data)?;
            let owner = resource.owner().ok_or(Error::Badarg)?;
            dreamvm_bif_inet::prepare_classic_tcp_command_untraced(&source, bytes)
                .map(|command| {
                    command.with_driver_home(
                        resource.delivery_registry(),
                        owner,
                        port.clone(),
                        self.original_home(),
                    )
                })
                .map(dreamvm_bif_inet::PreparedClassicDriverCommand::from)
                .map_err(|_| Error::Badarg)
        }
    }

    /// Borrow the original same-VM callback notice route for any classic driver.
    #[doc(hidden)]
    pub fn classic_driver_delivery_route(
        &self,
        port: &DreamPort,
    ) -> Result<
        Option<Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>>,
        PortIdentityError,
    > {
        let id = self.require_local_port(port)?;
        Ok(match self.classic_ports.get(&id) {
            Some(ClassicPortSeat::Live { resource, .. }) => Some(resource.delivery_registry()),
            _ => None,
        })
    }

    /// Qualify a genuine flat output callback before traversing original iodata.
    /// Linked inet rows have no such callback.
    #[doc(hidden)]
    #[must_use]
    pub fn selected_flat_command_callback_available(&self, port: &DreamPort) -> bool {
        let Ok(id) = self.require_local_port(port) else {
            return false;
        };
        self.ports.contains_key(&id)
            || self.ram_files.contains_key(&id)
            || self.ip_tracers.contains_key(&id)
    }

    /// Decide busy before flattening or packet framing an original port send.
    ///
    /// # Errors
    /// Returns original identity refusal before publication.
    #[doc(hidden)]
    pub fn prepare_port_send_busy(
        &mut self,
        port: &DreamPort,
        nosuspend: bool,
    ) -> Result<SelectedPortSendBusyAdmission, crate::ResidentPortCommandError> {
        use crate::ResidentPortCommandError as Error;
        use SelectedPortSendBusyAdmission as Admission;
        let id = self.require_local_port(port).map_err(|_| Error::Badarg)?;
        if let Some(ClassicPortSeat::Live { resource, .. }) = self.classic_ports.get(&id) {
            return Ok(match resource.selected_busy_output() {
                None => Admission::NotBusy,
                Some(_) if nosuspend => Admission::NoSuspend,
                Some(busy) => Admission::Drain(Box::pin(busy.drained())),
            });
        }
        let Some(original) = self.ports.get(&id) else {
            return Ok(Admission::NotBusy);
        };
        if !original.selected_busy_snapshot() {
            return Ok(Admission::NotBusy);
        }
        if nosuspend {
            return Ok(Admission::NoSuspend);
        }
        let drain = original.selected_busy_drain();
        Ok(Admission::Drain(drain))
    }

    /// Reserve the original busy observation on the caller's monitor FIFO.
    ///
    /// # Errors
    /// Returns monitor-storage refusal without publishing the observation.
    #[doc(hidden)]
    pub fn prepare_port_busy_suspend(
        &mut self,
        caller: &DreamPid,
        port: &DreamPort,
    ) -> Result<PreparedPortBusySuspend<'_>, crate::ResidentPortCommandError> {
        self.reserve_selected_busy_suspend(true)
            .map_err(|_| crate::ResidentPortCommandError::SystemLimit)?;
        Ok(PreparedPortBusySuspend {
            table: self,
            caller: caller.clone(),
            port: port.clone(),
        })
    }

    /// Admit the original flat command without entering its output callback.
    /// RAM/IP driver decoding remains after RECEIVE. OS preserves its original
    /// busy snapshot and dormant worker; `None` is the nosuspend busy result.
    ///
    /// # Errors
    /// Returns typed refusal before any driver effect. The caller retains the
    /// original flat bytes and arbitrary owned input for retry.
    ///
    /// # Panics
    /// Panics if the exact OS-only admission returns a different driver kind.
    #[doc(hidden)]
    pub fn prepare_flat_port_command(
        &mut self,
        port: &DreamPort,
        bytes: &[u8],
        policy: crate::ResidentPortCommandPolicy,
        bang: bool,
    ) -> Result<Option<SelectedFlatPortCommandDriver>, crate::ResidentPortCommandError> {
        use crate::ResidentPortCommandError as Error;
        let id = self.require_local_port(port).map_err(|_| Error::Badarg)?;
        if policy.force {
            return Err(Error::Notsup);
        }
        if self.ram_files.contains_key(&id) {
            return Ok(Some(SelectedFlatPortCommandDriver::Ram));
        }
        if self.ip_tracers.contains_key(&id)
            || self.ports.get(&id).is_some_and(|p| p.is_file_tracer())
        {
            return Ok(Some(SelectedFlatPortCommandDriver::Tracer));
        }
        let Some(port_object) = self.ports.get(&id) else {
            return Err(Error::Badarg);
        };
        let already_busy = !bang && port_object.selected_busy_snapshot();
        if policy.nosuspend && already_busy {
            return Ok(None);
        }
        if port_object.selected_packet_output_overflows(bytes.len()) {
            return Ok(Some(SelectedFlatPortCommandDriver::PacketOverflow));
        }
        let mut commands = Vec::new();
        commands
            .try_reserve_exact(1)
            .map_err(|_| Error::SystemLimit)?;
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(bytes.len())
            .map_err(|_| Error::SystemLimit)?;
        owned.extend_from_slice(bytes);
        if bang && !already_busy {
            let write = port_object
                .prepare_selected_trace_write(owned)
                .map_err(|(error, _)| match error {
                    crate::SelectedPortWriteError::Badarg => Error::Badarg,
                    crate::SelectedPortWriteError::SystemLimit => Error::SystemLimit,
                })?;
            commands.push(PreparedOwnedPortCommand {
                port: port.clone(),
                attributed: dreamvm_resources::async_bif::current_pid(),
                suspended: false,
                write: PreparedOwnedPortWrite::Accepted(write),
            });
            return Ok(Some(SelectedFlatPortCommandDriver::Os(commands)));
        }

        match self.prepare_os_command_with_busy_snapshot(port, owned, already_busy)? {
            SelectedPortCommandPreparation::Busy => Ok(None),
            SelectedPortCommandPreparation::Prepared(command) => {
                commands.push(command.into_owned());
                Ok(Some(SelectedFlatPortCommandDriver::Os(commands)))
            }
            SelectedPortCommandPreparation::Tracer(_) => {
                unreachable!("the exact Home table admitted an OS command")
            }
        }
    }

    /// Prepare one selected command without queue, driver, or accounting work.
    ///
    /// OS workers wait on a private start latch until the lexical trap and
    /// continuation are installed. RAM-file bytes return to the upper frame so
    /// it can enter the driver's borrowing transaction in that same frame.
    #[doc(hidden)]
    pub fn prepare_port_command_owned(
        &mut self,
        port: &DreamPort,
        data: Vec<u8>,
        policy: crate::ResidentPortCommandPolicy,
    ) -> Result<SelectedPortCommandPreparation<'_>, crate::ResidentPortCommandError> {
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortCommandError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortCommandError::Badarg);
        }
        if policy.force {
            return Err(crate::ResidentPortCommandError::Notsup);
        }
        if self.ram_files.contains_key(&port_id) {
            return Err(crate::ResidentPortCommandError::Badarg);
        }
        if let Some((tracer, _, _, _)) = self.ip_tracers.get_mut(&port_id) {
            let payload_len = data.len();
            let frame = tracer
                .prepare_output(data)
                .map_err(|_| crate::ResidentPortCommandError::SystemLimit)?;
            let profile_activity = self
                .profile_activity
                .reserve(port.clone(), Arc::clone(&tracer.profile_active_workers))
                .map_err(|()| crate::ResidentPortCommandError::SystemLimit)?;
            return Ok(SelectedPortCommandPreparation::Tracer(
                PreparedPortTracerCommand {
                    port_id,
                    frame: PreparedTracerFrame::Ip(frame),
                    profile_activity,
                    payload_len,
                },
            ));
        }
        if let Some(file) = self.ports.get(&port_id).filter(|p| p.is_file_tracer()) {
            if !file.file_tracer_is_live() || u32::try_from(data.len()).is_err() {
                return Err(crate::ResidentPortCommandError::Badarg);
            }
            let payload_len = data.len();
            let profile_activity = self
                .profile_activity
                .reserve(port.clone(), file.profile_active_workers())
                .map_err(|()| crate::ResidentPortCommandError::SystemLimit)?;
            return Ok(SelectedPortCommandPreparation::Tracer(
                PreparedPortTracerCommand {
                    port_id,
                    frame: PreparedTracerFrame::File(data),
                    profile_activity,
                    payload_len,
                },
            ));
        }
        let Some(os_port) = self.ports.get(&port_id) else {
            return Err(crate::ResidentPortCommandError::Badarg);
        };
        let already_busy = os_port.selected_busy_snapshot();
        if policy.nosuspend && already_busy {
            return Ok(SelectedPortCommandPreparation::Busy);
        }
        self.prepare_os_command_with_busy_snapshot(port, data, already_busy)
    }

    fn prepare_os_command_with_busy_snapshot(
        &mut self,
        port: &DreamPort,
        data: Vec<u8>,
        already_busy: bool,
    ) -> Result<SelectedPortCommandPreparation<'_>, crate::ResidentPortCommandError> {
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortCommandError::Badarg)?;
        let attributed = dreamvm_resources::async_bif::current_pid();
        if already_busy {
            self.reserve_selected_busy_suspend(attributed.is_some())
                .map_err(|error| match error {
                    crate::SelectedPortWriteError::Badarg => {
                        crate::ResidentPortCommandError::Badarg
                    }
                    crate::SelectedPortWriteError::SystemLimit => {
                        crate::ResidentPortCommandError::SystemLimit
                    }
                })?;
        }
        let write = self
            .ports
            .get(&port_id)
            .expect("the selected command retains the exact OS port")
            .prepare_owned_with_busy_snapshot(data, already_busy)
            .map_err(|error| match error {
                crate::SelectedPortWriteError::Badarg => crate::ResidentPortCommandError::Badarg,
                crate::SelectedPortWriteError::SystemLimit => {
                    crate::ResidentPortCommandError::SystemLimit
                }
            })?;
        Ok(SelectedPortCommandPreparation::Prepared(
            PreparedPortCommand {
                table: self,
                port: port.clone(),
                attributed,
                suspended: already_busy,
                write,
            },
        ))
    }

    /// Prepare one RAM-file command without changing file or table state.
    ///
    /// `Ok(None)` means the exact live target is not a RAM-file port. A
    /// returned guard borrows the table until its allocation-free commit, so
    /// the driver and prepared file state remain unchanged. Its restricted
    /// trace capability can publish preceding events without mutating the file.
    #[doc(hidden)]
    pub fn prepare_ram_file_command<'table, 'command>(
        &'table mut self,
        port: &DreamPort,
        data: &'command [u8],
    ) -> Result<Option<PreparedPortRamCommand<'table, 'command>>, crate::ResidentPortCommandError>
    {
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortCommandError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortCommandError::Badarg);
        }
        let io_accounting = Arc::clone(&self.io_accounting);
        let pending_messages = Arc::clone(&self.pending_messages);
        let Some((file, _, _)) = self.ram_files.get_mut(&port_id) else {
            return Ok(None);
        };
        let active_workers = Arc::clone(&file.profile_active_workers);
        let command = file.prepare_command(data).map_err(
            |crate::ram_file::RamFilePrepareError::Storage| {
                crate::ResidentPortCommandError::SystemLimit
            },
        )?;
        let profile_activity = self
            .profile_activity
            .reserve(port.clone(), active_workers)
            .map_err(|()| crate::ResidentPortCommandError::SystemLimit)?;
        Ok(Some(PreparedPortRamCommand {
            table: self,
            port_id,
            command,
            profile_activity,
            io_accounting,
            pending_messages,
            payload_len: data.len(),
        }))
    }

    /// Admit raw TCP shutdown at the exact original canonical Live row.
    ///
    /// # Errors
    /// Storage or unjoined deferred-output refusal preserves the original call.
    #[doc(hidden)]
    pub fn prepare_classic_control_shutdown(
        &self,
        port: &DreamPort,
        operation: u32,
        data: &[u8],
    ) -> Result<
        Option<dreamvm_bif_inet::PreparedClassicShutdownControl>,
        crate::ResidentPortControlError,
    > {
        let key = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(key) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        match self.classic_ports.get(&key) {
            Some(ClassicPortSeat::Live {
                port: current,
                resource,
                ..
            }) if current == port => resource
                .prepare_control_shutdown(operation, data, self.home)
                .map_err(|()| crate::ResidentPortControlError::SystemLimit),
            _ => Ok(None),
        }
    }

    /// Admit raw SETOPTS from the original canonical classic Live resource.
    #[doc(hidden)]
    pub fn prepare_classic_control_setopts(
        &self,
        port: &DreamPort,
        operation: u32,
        data: &[u8],
    ) -> Result<
        Option<dreamvm_bif_inet::PreparedClassicSetoptsControl>,
        crate::ResidentPortControlError,
    > {
        let key = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(key) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        match self.classic_ports.get(&key) {
            Some(ClassicPortSeat::Live {
                port: current,
                resource,
                ..
            }) if current == port => resource
                .prepare_control_setopts(operation, data)
                .map_err(|()| crate::ResidentPortControlError::SystemLimit),
            _ => Ok(None),
        }
    }

    /// Admit descriptor mutation using the same original classic Home row.
    ///
    /// # Errors
    /// Refuses an invalid Port or allocation before executing the callback.
    #[doc(hidden)]
    pub fn prepare_classic_descriptor_control(
        &self,
        port: &DreamPort,
        operation: u32,
        data: &[u8],
    ) -> Result<
        Option<dreamvm_bif_inet::PreparedClassicDescriptorControl>,
        crate::ResidentPortControlError,
    > {
        let key = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(key) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        match self.classic_ports.get(&key) {
            Some(ClassicPortSeat::Live {
                port: current,
                resource,
                ..
            }) if current == port => resource
                .prepare_descriptor_control(operation, data)
                .map_err(|()| crate::ResidentPortControlError::SystemLimit),
            _ => Ok(None),
        }
    }

    /// Prepare query bytes from the original canonical classic Live row.
    /// No placeholder inet driver or derived weak lookup participates.
    #[doc(hidden)]
    pub fn prepare_classic_control_query(
        &self,
        port: &DreamPort,
        operation: u32,
        data: &[u8],
    ) -> Result<
        Option<dreamvm_bif_inet::PreparedClassicControlQuery>,
        crate::ResidentPortControlError,
    > {
        let key = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(key) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        match self.classic_ports.get(&key) {
            Some(ClassicPortSeat::Live {
                port: current,
                resource,
                ..
            }) if current == port => resource
                .prepare_control_query(operation, data)
                .map_err(|()| crate::ResidentPortControlError::SystemLimit),
            _ => Ok(None),
        }
    }

    /// Prepare a linked inet control reply without publishing socket state.
    ///
    /// `Ok(None)` means the port belongs to another driver. An inet command
    /// whose protocol is pending returns `Badarg`; this remains an explicit
    /// integration dependency for the full `prim_inet` protocol. The initial
    /// cut covers `INET_REQ_OPEN` and descriptor-local fixed-width SETOPTS
    /// and GETOPTS records.
    #[doc(hidden)]
    pub fn prepare_inet_driver_control(
        &mut self,
        port: &DreamPort,
        operation: u32,
        data: &[u8],
    ) -> Result<Option<PreparedInetPortControl<'_>>, crate::ResidentPortControlError> {
        const INET_CONTROL_MAGIC: u32 = 0x03f1_a300;
        const INET_REQ_OPEN: u32 = 1;
        const INET_REQ_PEER: u32 = 4;
        const INET_REQ_NAME: u32 = 5;
        const INET_REQ_SETOPTS: u32 = 7;
        const INET_REQ_GETOPTS: u32 = 8;
        const INET_REQ_GETSTAT: u32 = 11;
        const INET_REQ_GETHOSTNAME: u32 = 12;
        const INET_REQ_GETFD: u32 = 14;
        const INET_REQ_GETTYPE: u32 = 15;
        const INET_REQ_GETSTATUS: u32 = 16;
        const INET_REQ_GETSERVBYNAME: u32 = 17;
        const INET_REQ_GETSERVBYPORT: u32 = 18;
        const INET_REQ_SETNAME: u32 = 19;
        const INET_REQ_SETPEER: u32 = 20;
        const INET_REQ_GETIFLIST: u32 = 21;
        const INET_REQ_IFGET: u32 = 22;
        const INET_REQ_IFSET: u32 = 23;
        const INET_REQ_GETIFADDRS: u32 = 25;
        const INET_REQ_GETLADDRS: u32 = 29;
        const INET_REQ_GETPADDRS: u32 = 30;
        const TCP_REQ_UNRECV: u32 = 43;

        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        let Some((driver, _, owner, ..)) = self.inet_drivers.get_mut(&port_id) else {
            return Ok(None);
        };
        let active_workers = driver.profile_active_workers();
        let owner = owner.clone();
        let kind = if driver.protocol() == dreamvm_bif_inet::InetDriverProtocol::Udp {
            dreamvm_resources::socket_delivery::SocketKind::Udp
        } else {
            dreamvm_resources::socket_delivery::SocketKind::Tcp
        };
        let command = operation.checked_sub(INET_CONTROL_MAGIC);
        let prepared = match command {
            Some(INET_REQ_GETSTATUS) => {
                let reply = driver.local_status_reply();
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(reply.len())
                    .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                owned.extend_from_slice(&reply);
                Ok(Some(PreparedInetPortControl {
                    reply: owned,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_GETFD) => {
                let fd_reply = driver.local_fd_reply();
                let reply: &[u8] = fd_reply
                    .as_ref()
                    .map_or(b"\0einval", |reply| reply.as_slice());
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(reply.len())
                    .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                owned.extend_from_slice(reply);
                Ok(Some(PreparedInetPortControl {
                    reply: owned,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_GETTYPE) => {
                let type_reply = driver.local_type_reply();
                let reply: &[u8] = match &type_reply {
                    Some(reply) => reply,
                    None => b"\0einval",
                };
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(reply.len())
                    .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                owned.extend_from_slice(reply);
                Ok(Some(PreparedInetPortControl {
                    reply: owned,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_NAME) => {
                let reply = match driver.local_name_reply() {
                    Ok(reply) => reply,
                    Err(InetDriverNameError::Unopened) => {
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1 + b"ebadf".len())
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(0);
                        reply.extend_from_slice(b"ebadf");
                        reply
                    }
                    Err(InetDriverNameError::Host(error)) => {
                        selected_inet_control_reply(Some(InetDriverOpenError::Host(error)))?
                    }
                    Err(InetDriverNameError::Invalid) => {
                        selected_inet_control_reply(Some(InetDriverOpenError::Invalid))?
                    }
                    Err(InetDriverNameError::Storage) => {
                        return Err(crate::ResidentPortControlError::SystemLimit);
                    }
                };
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_GETOPTS) => {
                let reply = match driver.local_getopts(data) {
                    Ok(reply) => reply,
                    Err(InetDriverGetoptsError::Invalid) => {
                        selected_inet_control_reply(Some(InetDriverOpenError::Invalid))?
                    }
                    Err(InetDriverGetoptsError::Unsupported) => {
                        return Err(crate::ResidentPortControlError::Badarg);
                    }
                    Err(InetDriverGetoptsError::Storage) => {
                        return Err(crate::ResidentPortControlError::SystemLimit);
                    }
                };
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_SETOPTS) => {
                let options = driver
                    .prepare_local_setopts(data)
                    .map_err(|_| crate::ResidentPortControlError::Badarg)?;
                let mut notices = Vec::new();
                let count = options.passive_notices();
                if count != 0 {
                    let deliveries = dreamvm_resources::socket_delivery::current_registry()
                        .filter(|route| route.accepts_owner(&owner))
                        .ok_or(crate::ResidentPortControlError::Badarg)?;
                    notices
                        .try_reserve_exact(count)
                        .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                    for _ in 0..count {
                        notices.push(
                            deliveries
                                .prepare_passive_notice(owner.clone(), port.clone(), kind)
                                .map_err(|_| crate::ResidentPortControlError::SystemLimit)?,
                        );
                    }
                }
                let error = (!options.accepted()).then_some(InetDriverOpenError::Invalid);
                Ok(Some(PreparedInetPortControl {
                    reply: selected_inet_control_reply(error)?,
                    effect: PreparedInetPortControlEffect::Setopts { options, notices },
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_OPEN) => {
                let (open, error) = match driver.prepare_open(data) {
                    Ok(open) => (Some(open), None),
                    Err(InetDriverOpenError::ResourceLimit) => {
                        return Err(crate::ResidentPortControlError::SystemLimit);
                    }
                    Err(error) => (None, Some(error)),
                };
                Ok(Some(PreparedInetPortControl {
                    reply: selected_inet_control_reply(error)?,
                    effect: open.map_or(
                        PreparedInetPortControlEffect::None,
                        PreparedInetPortControlEffect::Open,
                    ),
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_PEER) => {
                let reply = match driver.local_peer_reply() {
                    Ok(reply) => reply,
                    Err(InetDriverNameError::Unopened) => {
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1 + b"enotconn".len())
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(0);
                        reply.extend_from_slice(b"enotconn");
                        reply
                    }
                    Err(InetDriverNameError::Host(error)) => {
                        selected_inet_control_reply(Some(InetDriverOpenError::Host(error)))?
                    }
                    Err(InetDriverNameError::Invalid) => {
                        selected_inet_control_reply(Some(InetDriverOpenError::Invalid))?
                    }
                    Err(InetDriverNameError::Storage) => {
                        return Err(crate::ResidentPortControlError::SystemLimit);
                    }
                };
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_GETSTAT) => {
                let values = [0u64; 10];
                let reply = match dreamvm_bif_inet::getstat_bytes(data, &values) {
                    Ok(reply) => reply,
                    Err(err) => {
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1 + err.len())
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(0);
                        reply.extend_from_slice(err.as_bytes());
                        reply
                    }
                };
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_GETHOSTNAME) => {
                let reply = match dreamvm_bif_inet::gethostname_bytes(data) {
                    Ok(reply) => reply,
                    Err(err) => {
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1 + err.len())
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(0);
                        reply.extend_from_slice(err.as_bytes());
                        reply
                    }
                };
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_GETSERVBYNAME) => {
                let reply = match dreamvm_bif_inet::servbyname_bytes(data) {
                    Ok(reply) => reply,
                    Err(err) => {
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1 + err.len())
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(0);
                        reply.extend_from_slice(err.as_bytes());
                        reply
                    }
                };
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_GETSERVBYPORT) => {
                let reply = match dreamvm_bif_inet::servbyport_bytes(data) {
                    Ok(reply) => reply,
                    Err(err) => {
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1 + err.len())
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(0);
                        reply.extend_from_slice(err.as_bytes());
                        reply
                    }
                };
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_GETIFLIST) => {
                let reply = match driver.local_getiflist_reply(data) {
                    Ok(reply) => reply,
                    Err(err) => {
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1 + err.len())
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(0);
                        reply.extend_from_slice(err.as_bytes());
                        reply
                    }
                };
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_IFGET) => {
                let reply = match driver.local_ifget_reply(data) {
                    Ok(reply) => reply,
                    Err(err) => {
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1 + err.len())
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(0);
                        reply.extend_from_slice(err.as_bytes());
                        reply
                    }
                };
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_IFSET) => {
                let reply = match driver.local_ifset_reply(data) {
                    Ok(reply) => reply,
                    Err(err) => {
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1 + err.len())
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(0);
                        reply.extend_from_slice(err.as_bytes());
                        reply
                    }
                };
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_GETIFADDRS) => {
                let reply = match driver.local_ifaddrs_reply(data) {
                    Ok(reply) => reply,
                    Err(err) => {
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1 + err.len())
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(0);
                        reply.extend_from_slice(err.as_bytes());
                        reply
                    }
                };
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_GETLADDRS) => {
                let reply = match driver.local_addrs_reply(data, false) {
                    Ok(reply) => reply,
                    Err(err) => {
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1 + err.len())
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(0);
                        reply.extend_from_slice(err.as_bytes());
                        reply
                    }
                };
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_GETPADDRS) => {
                let reply = match driver.local_addrs_reply(data, true) {
                    Ok(reply) => reply,
                    Err(err) => {
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1 + err.len())
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(0);
                        reply.extend_from_slice(err.as_bytes());
                        reply
                    }
                };
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_SETNAME) => {
                let sfamily = driver.opened_family();
                match dreamvm_bif_inet::parse_endpoint_wire(data, sfamily) {
                    Ok(endpoint) => {
                        driver.set_name_override(endpoint);
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1)
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(1);
                        Ok(Some(PreparedInetPortControl {
                            reply,
                            effect: PreparedInetPortControlEffect::None,
                            profile_activity: None,
                        }))
                    }
                    Err(err) => {
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1 + err.len())
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(0);
                        reply.extend_from_slice(err.as_bytes());
                        Ok(Some(PreparedInetPortControl {
                            reply,
                            effect: PreparedInetPortControlEffect::None,
                            profile_activity: None,
                        }))
                    }
                }
            }
            Some(INET_REQ_SETPEER) => {
                let sfamily = driver.opened_family();
                match dreamvm_bif_inet::parse_endpoint_wire(data, sfamily) {
                    Ok(endpoint) => {
                        driver.set_peer_override(endpoint);
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1)
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(1);
                        Ok(Some(PreparedInetPortControl {
                            reply,
                            effect: PreparedInetPortControlEffect::None,
                            profile_activity: None,
                        }))
                    }
                    Err(err) => {
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1 + err.len())
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(0);
                        reply.extend_from_slice(err.as_bytes());
                        Ok(Some(PreparedInetPortControl {
                            reply,
                            effect: PreparedInetPortControlEffect::None,
                            profile_activity: None,
                        }))
                    }
                }
            }
            Some(TCP_REQ_UNRECV) => {
                let err: &[u8] = if driver.protocol() == dreamvm_bif_inet::InetDriverProtocol::Udp {
                    b"exbadport"
                } else {
                    b"enotconn"
                };
                let mut reply = Vec::new();
                reply
                    .try_reserve_exact(1 + err.len())
                    .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                reply.push(0);
                reply.extend_from_slice(err);
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            _ => Err(crate::ResidentPortControlError::Badarg),
        }?;
        let mut prepared = prepared.expect("one supported inet control has a prepared reply");
        let activity = self
            .profile_activity
            .reserve(port.clone(), active_workers)
            .map_err(|()| crate::ResidentPortControlError::SystemLimit)?;
        prepared.profile_activity = Some(activity);
        Ok(Some(prepared))
    }

    /// Parse one linked inet bind request without mutating the host socket.
    ///
    /// `None` means a live non-inet port. The inner error is an OTP private
    /// control reply, not a process exception; callers may encode it through
    /// [`selected_inet_bind_reply`] without admitting a host effect.
    #[doc(hidden)]
    pub fn prepare_inet_bind_request(
        &self,
        port: &DreamPort,
        data: &[u8],
    ) -> Result<
        Option<Result<InetDriverBindRequest, InetDriverBindError>>,
        crate::ResidentPortControlError,
    > {
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        Ok(self
            .inet_drivers
            .get(&port_id)
            .map(|(driver, ..)| driver.prepare_bind_request(data)))
    }

    /// Reserve both runnable-port edges for a BIND or LISTEN callback.
    ///
    /// The scheduler calls this only after the private request parser finds a
    /// live inet driver. The token has no table borrow, so the admitted host
    /// effect can borrow the same slot before the token commits and drops.
    #[doc(hidden)]
    pub fn prepare_inet_driver_callback_activity(
        &self,
        port: &DreamPort,
    ) -> Result<Option<PreparedInetPortActivity>, crate::ResidentPortControlError> {
        let id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(id) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        let Some((driver, ..)) = self.inet_drivers.get(&id) else {
            return Ok(None);
        };
        let profile_activity = self
            .profile_activity
            .reserve(port.clone(), driver.profile_active_workers())
            .map_err(|()| crate::ResidentPortControlError::SystemLimit)?;
        Ok(Some(PreparedInetPortActivity { profile_activity }))
    }

    /// Run one source-free bind request after the scheduler admits a one-shot
    /// terminal, retaining the returned result for destination retries.
    ///
    /// `None` is a live non-inet port. A stale socket generation never runs
    /// the host syscall and is reported separately from OTP's private bind
    /// errors. This method must not be called again for a `Finished` result.
    #[doc(hidden)]
    pub fn bind_inet_driver_after_admission(
        &mut self,
        port: &DreamPort,
        request: &InetDriverBindRequest,
    ) -> Result<Option<InetDriverBindEffectResult>, crate::ResidentPortControlError> {
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        Ok(self
            .inet_drivers
            .get_mut(&port_id)
            .map(|(driver, ..)| driver.bind_after_admission(request)))
    }

    /// Parse one linked TCP LISTEN backlog without touching the socket.
    ///
    /// `None` is a live non-inet port. The inner error is an OTP private
    /// control reply, including `exbadport` for a UDP linked driver.
    #[doc(hidden)]
    pub fn prepare_inet_listen_request(
        &self,
        port: &DreamPort,
        data: &[u8],
    ) -> Result<
        Option<Result<InetDriverListenRequest, InetDriverListenError>>,
        crate::ResidentPortControlError,
    > {
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        Ok(self
            .inet_drivers
            .get(&port_id)
            .map(|(driver, ..)| driver.prepare_listen_request(data)))
    }

    /// Run one source-free LISTEN request after the scheduler admits its trap.
    ///
    /// `None` is a live non-inet port. The caller must save the exact
    /// `Finished` result for destination retries, never invoking this twice.
    #[doc(hidden)]
    pub fn listen_inet_driver_after_admission(
        &mut self,
        port: &DreamPort,
        request: &InetDriverListenRequest,
    ) -> Result<Option<InetDriverListenEffectResult>, crate::ResidentPortControlError> {
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        Ok(self
            .inet_drivers
            .get_mut(&port_id)
            .map(|(driver, ..)| driver.listen_after_admission(request)))
    }

    /// Reserve the one possible selected busy-suspend record before writing.
    fn reserve_selected_busy_suspend(
        &mut self,
        attributed: bool,
    ) -> Result<(), crate::SelectedPortWriteError> {
        if !attributed {
            return Ok(());
        }
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_busy_suspend_reservation) {
            return Err(crate::SelectedPortWriteError::SystemLimit);
        }
        self.busy_suspends
            .try_reserve(1)
            .map_err(|_| crate::SelectedPortWriteError::SystemLimit)
    }

    fn record_busy_suspend(&mut self, pid: DreamPid, port: DreamPort) {
        self.busy_suspends.push_back(SelectedBusyPortSuspend {
            source: (pid, port),
            recipients: None,
            delivered: 0,
        });
    }

    /// Install one selected immutable opaque data owner on a live port.
    ///
    /// The source is conserved on a missing port. A successful replacement
    /// returns the displaced owner so its destructor can run under scheduler
    /// containment after the table borrow has ended.
    ///
    /// # Errors
    ///
    /// Returns the foreign identity rejection together with the exact input
    /// owner, without mutating this table.
    #[doc(hidden)]
    pub fn set_port_data_owned(
        &mut self,
        port: &DreamPort,
        data: OwnedTerm,
    ) -> Result<SelectedPortDataSet, (PortIdentityError, OwnedTerm)> {
        let port_id = match self.require_local_port(port) {
            Ok(port_id) => port_id,
            Err(error) => return Err((error, data)),
        };
        if !self.port_exists(port_id) {
            return Ok(SelectedPortDataSet::Missing(data));
        }
        if !self.port_data.contains_key(&port_id) {
            #[cfg(test)]
            if std::mem::take(&mut self.fail_next_port_data_reservation) {
                return Err((PortIdentityError::Storage, data));
            }
            if self.port_data.try_reserve(1).is_err() {
                return Err((PortIdentityError::Storage, data));
            }
        }
        let previous = self.port_data.insert(port_id, data);
        Ok(SelectedPortDataSet::Stored(SelectedPortDataUpdate {
            previous,
        }))
    }

    /// Reserve one selected opaque-data replacement while the exact source
    /// remains owned by a borrowing commit guard.
    ///
    /// Every map growth point completes before the caller publishes its BEAM
    /// terminal. The returned guard then commits without allocation.
    #[doc(hidden)]
    pub fn prepare_port_data_owned(
        &mut self,
        port: &DreamPort,
        source: OwnedTerm,
    ) -> Result<SelectedPortDataPreparation<'_>, (PortIdentityError, OwnedTerm)> {
        let port_id = match self.require_local_port(port) {
            Ok(port_id) => port_id,
            Err(error) => return Err((error, source)),
        };
        if !self.port_exists(port_id) {
            return Ok(SelectedPortDataPreparation::Missing(source));
        }
        if !self.port_data.contains_key(&port_id) {
            #[cfg(test)]
            if std::mem::take(&mut self.fail_next_port_data_reservation) {
                return Err((PortIdentityError::Storage, source));
            }
            if self.port_data.try_reserve(1).is_err() {
                return Err((PortIdentityError::Storage, source));
            }
        }
        Ok(SelectedPortDataPreparation::Prepared(PreparedPortDataSet {
            table: self,
            port_id,
            source,
        }))
    }

    /// Snapshot one live selected port's immutable opaque data owner.
    ///
    /// The outer `Option` distinguishes a missing port from its initial
    /// `undefined` slot. A stored value is cloned while the table remains
    /// borrowed and survives independently through destination construction.
    ///
    /// # Errors
    ///
    /// Returns [`PortIdentityError::NonLocalPort`] for an identity outside
    /// this table's VM domain.
    #[doc(hidden)]
    pub fn get_port_data_owned(
        &self,
        port: &DreamPort,
    ) -> Result<Option<SelectedPortDataSnapshot>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        if !self.port_exists(port_id) {
            return Ok(None);
        }
        Ok(Some(match self.port_data.get(&port_id) {
            Some(data) => SelectedPortDataSnapshot::Value(data.clone()),
            None => SelectedPortDataSnapshot::Undefined,
        }))
    }
}
