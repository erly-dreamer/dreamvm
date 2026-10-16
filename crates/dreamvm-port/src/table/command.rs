//! Port io commands: owned, RAM, tracer and inet control staging, data-set, and bind replies.

use super::*;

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
            Self::Ram | Self::Tracer => Ok(()),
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
                pending_messages.fetch_add(1, Ordering::Relaxed);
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
                pending_messages.fetch_add(1, Ordering::Relaxed);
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
