//! Selected lexical port-call protocol.
//!
//! The active interpreter decodes process words while it owns the sole
//! process-term lender, then moves one of these host-valued calls into the
//! port settlement frame. Arbitrary values cross that boundary only through
//! `OwnedTerm`; argument-return terminals retain an ordinal instead.

use dreamvm_term::{
    AtomIndex, BuiltTerm, FragmentBigIntSign, OwnedBinaryBytes, OwnedTerm, OwnedTermVisitEvent,
    OwnedTermVisitFailure, OwnedTermVisitor, Pid, Port, PreparedTermBuildPlan, Ref,
    RegionSetTermBuildRejection, TermBuilder,
};
use erly_symbols::Atom;

use crate::{PortConfig, PortWrite, SelectedPortDataSnapshot, SelectedPortWriteOutcome};

fn selected_port_byte_list<'build>(
    builder: &mut TermBuilder<'build>,
    bytes: &[u8],
    mut tail: BuiltTerm<'build>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    for byte in bytes.iter().rev().copied() {
        let byte = builder.small(i64::from(byte))?;
        tail = builder.cons(byte, tail)?;
    }
    Ok(tail)
}

/// Prepare one destination-owner build for a guarded port delivery.
///
/// The host message is cloned while its exact FIFO source remains installed.
/// The returned semantic plan owns every byte needed by destination import,
/// so the scheduler can publish it before committing and retiring that source.
#[doc(hidden)]
pub fn prepare_selected_port_message_plan(
    port: &Port,
    message: &crate::PortMessage,
    binary_mode: bool,
) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
    let port = port.clone();
    let message = message.clone_delivery()?;
    PreparedTermBuildPlan::build(0, move |builder, roots| {
        if !roots.is_empty() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let port = builder.port(port)?;
        let result = match message {
            crate::PortMessage::Data(bytes) => {
                let payload = if binary_mode {
                    builder.binary(OwnedBinaryBytes::from_vec(bytes))?
                } else {
                    let nil = builder.nil()?;
                    selected_port_byte_list(builder, &bytes, nil)?
                };
                let data = builder.atom(Atom::known("data"))?;
                let data = builder.tuple(&[data, payload])?;
                builder.tuple(&[port, data])?
            }
            crate::PortMessage::LineData { bytes, eol } => {
                let payload = if binary_mode {
                    builder.binary(OwnedBinaryBytes::from_vec(bytes))?
                } else {
                    let nil = builder.nil()?;
                    selected_port_byte_list(builder, &bytes, nil)?
                };
                let line_tag = builder.atom(Atom::known(if eol { "eol" } else { "noeol" }))?;
                let line = builder.tuple(&[line_tag, payload])?;
                let data = builder.atom(Atom::known("data"))?;
                let data = builder.tuple(&[data, line])?;
                builder.tuple(&[port, data])?
            }
            crate::PortMessage::RamReply(reply) => {
                let tail = match reply.binary_tail {
                    Some(bytes) if binary_mode => {
                        builder.binary(OwnedBinaryBytes::from_vec(bytes))?
                    }
                    Some(bytes) => {
                        let nil = builder.nil()?;
                        selected_port_byte_list(builder, &bytes, nil)?
                    }
                    None => builder.nil()?,
                };
                let reply = selected_port_byte_list(builder, &reply.head, tail)?;
                let data = builder.atom(Atom::known("data"))?;
                let data = builder.tuple(&[data, reply])?;
                builder.tuple(&[port, data])?
            }
            crate::PortMessage::Eof => {
                let eof = builder.atom(Atom::known("eof"))?;
                builder.tuple(&[port, eof])?
            }
            crate::PortMessage::ExitStatus(code) => {
                let exit_status = builder.atom(Atom::known("exit_status"))?;
                let code = builder.small(i64::from(code))?;
                let status = builder.tuple(&[exit_status, code])?;
                builder.tuple(&[port, status])?
            }
            crate::PortMessage::Closed => {
                let closed = builder.atom(Atom::known("closed"))?;
                builder.tuple(&[port, closed])?
            }
            crate::PortMessage::Connected => {
                let connected = builder.atom(Atom::known("connected"))?;
                builder.tuple(&[port, connected])?
            }
            crate::PortMessage::DriverExit(_)
            | crate::PortMessage::Exit
            | crate::PortMessage::ReadEpisode(_)
            | crate::PortMessage::ReadProgress => {
                return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
            }
        };
        builder.select_result(result)
    })
}

/// Prepare one destination-owner build for a guarded port-monitor DOWN.
#[doc(hidden)]
pub fn prepare_selected_port_monitor_down_plan(
    down: &crate::PortMonitorDown,
    local_node: &Atom,
) -> Result<(PreparedTermBuildPlan, Vec<OwnedTerm>), RegionSetTermBuildRejection> {
    let reference = down.mref.clone();
    let object = down.object.clone();
    let local_node = local_node.clone();
    let mut owned = Vec::new();
    owned
        .try_reserve_exact(1)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    owned.push(down.reason.clone());
    let plan = PreparedTermBuildPlan::build(1, move |builder, roots| {
        let reason = builder.existing(
            roots
                .get(0)
                .ok_or(RegionSetTermBuildRejection::InvalidBuiltTerm)?,
        )?;
        let down = builder.atom(Atom::known("DOWN"))?;
        let reference = builder.reference(reference)?;
        let port_kind = builder.atom(Atom::known("port"))?;
        let object = match object {
            crate::PortDownObject::Handle(port) => builder.port(port)?,
            crate::PortDownObject::Name(name) => {
                let name = builder.atom(name.atom().clone())?;
                let node = builder.atom(local_node)?;
                builder.tuple(&[name, node])?
            }
        };
        let result = builder.tuple(&[down, reference, port_kind, object, reason])?;
        builder.select_result(result)
    })?;
    Ok((plan, owned))
}

/// Prepare `{monitor, SusPid, busy_port, Port}` for the system monitor.
#[doc(hidden)]
pub fn prepare_selected_busy_port_plan(
    suspended: &Pid,
    port: &Port,
) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
    prepare_selected_busy_monitor_plan(suspended, port, Atom::known("busy_port"))
}

/// Prepare `{monitor, SusPid, busy_dist_port, Port}` for the system monitor.
#[doc(hidden)]
pub fn prepare_selected_busy_dist_port_plan(
    suspended: &Pid,
    port: &Port,
) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
    prepare_selected_busy_monitor_plan(suspended, port, Atom::known("busy_dist_port"))
}

fn prepare_selected_busy_monitor_plan(
    suspended: &Pid,
    port: &Port,
    tag: Atom,
) -> Result<PreparedTermBuildPlan, RegionSetTermBuildRejection> {
    let suspended = suspended.clone();
    let port = port.clone();
    PreparedTermBuildPlan::build(0, move |builder, roots| {
        if !roots.is_empty() {
            return Err(RegionSetTermBuildRejection::InvalidBuiltTerm);
        }
        let monitor = builder.atom(Atom::known("monitor"))?;
        let suspended = builder.pid(suspended)?;
        let busy_port = builder.atom(tag)?;
        let port = builder.port(port)?;
        let result = builder.tuple(&[monitor, suspended, busy_port, port])?;
        builder.select_result(result)
    })
}

/// Host-valued open target decoded before the port table changes.
#[doc(hidden)]
pub enum ResidentPortOpen {
    Spawn(PortConfig),
    FileTracer {
        config: PortConfig,
        spec: crate::file_tracer::TraceFileSpec,
    },
    IpTracer {
        parallelism: bool,
        listen_port: u16,
        queue_size: usize,
        fill_always: bool,
        name: String,
    },
    FileDescriptor {
        input: i64,
        output: i64,
        config: PortConfig,
    },
    RamFile {
        parallelism: bool,
        binary_mode: bool,
        name: String,
    },
    InetDriver {
        parallelism: bool,
        protocol: dreamvm_bif_inet::InetDriverProtocol,
        binary_mode: bool,
        name: String,
    },
}

impl ResidentPortOpen {
    /// Borrow the accepted scheduler hint before the original Live admission.
    #[must_use]
    pub(crate) fn parallelism(&self) -> bool {
        match self {
            Self::Spawn(config)
            | Self::FileDescriptor { config, .. }
            | Self::FileTracer { config, .. } => config.parallelism,
            Self::IpTracer { parallelism, .. }
            | Self::RamFile { parallelism, .. }
            | Self::InetDriver { parallelism, .. } => *parallelism,
        }
    }
}

/// Typed selected open failure before a process-local exception is built.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum ResidentPortOpenError {
    Badopt,
    Badarg,
    SystemLimit,
    Errno(i32),
    Einval,
}

impl ResidentPortOpenError {
    /// OTP's raw `erts_internal:open_port/2` result atom for this failure.
    /// Host errors use `erl_errno_id`, including its unknown-code spelling.
    ///
    /// # Panics
    ///
    /// Panics if an internally generated errno name is not a valid atom.
    pub fn atom(self) -> Atom {
        match self {
            Self::Badopt => Atom::known("badopt"),
            Self::Badarg => Atom::known("badarg"),
            Self::SystemLimit => Atom::known("system_limit"),
            Self::Einval => Atom::known("einval"),
            Self::Errno(code) => {
                if let Some(name) = crate::errno::errno_name(code) {
                    Atom::from_utf8(name.as_bytes()).expect("OTP errno name is an atom")
                } else {
                    Atom::from_utf8(format!("errno_{code}").as_bytes())
                        .expect("OTP unknown errno name is an atom")
                }
            }
        }
    }
}

/// Terminal selected by one lexical port operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum ResidentPortReturnRole {
    /// Return the immediate atom `true`.
    True,
    /// Return the immediate atom `false`.
    False,
    /// Return a fixed atom chosen by the lower operation.
    Atom,
    /// Return the process argument at this lexical ordinal.
    Argument(u16),
}

/// Decoded `port_command/3` policy.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[doc(hidden)]
pub struct ResidentPortCommandPolicy {
    /// Request the OTP force path. DREAM reports `notsup` for current drivers.
    pub force: bool,
    /// Reject an already-busy port with `false` instead of parking.
    pub nosuspend: bool,
}

/// Selected host admission for one decoded port command.
#[doc(hidden)]
pub enum ResidentPortCommandAdmission {
    /// `nosuspend` observed an already-busy live port; no bytes were accepted.
    Busy,
    /// The driver accepted or parked the exact command.
    Write(PortWrite),
}

/// Typed selected command rejection before a process-local exception exists.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum ResidentPortCommandError {
    Badarg,
    Notsup,
    SystemLimit,
}

/// Typed selected control rejection before a process-local exception exists.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum ResidentPortControlError {
    Badarg,
    SystemLimit,
}

/// Typed prepublication failure from one decoded selected port call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum ResidentPortCallError {
    NoProc,
    Badarg,
    Notsup,
    SystemLimit,
}

/// Consume one detached selected value as Erlang iodata.
///
/// The lexical interpreter retains only the argument ordinal. The scheduler
/// first detaches that exact argument under its one running inventory, then
/// calls this decoder after the process-term read has ended. All traversal
/// and output growth is therefore source-owned host work, never allocation
/// inside a resident term read.
#[doc(hidden)]
pub fn decode_owned_port_iodata(source: OwnedTerm) -> Result<Vec<u8>, ResidentPortCallError> {
    #[derive(Clone, Copy)]
    struct ConsFrame {
        next_child: u8,
    }

    struct IodataVisitor {
        bytes: Vec<u8>,
        stack: Vec<ConsFrame>,
        root_complete: bool,
    }

    impl IodataVisitor {
        fn role_allows_byte(&self) -> bool {
            matches!(self.stack.last(), Some(ConsFrame { next_child: 0 }))
        }

        fn value_allowed(&self) -> bool {
            !self.root_complete && self.stack.last().is_none_or(|frame| frame.next_child < 2)
        }

        fn complete_value(&mut self) -> Result<(), ResidentPortCallError> {
            if let Some(parent) = self.stack.last_mut() {
                parent.next_child = parent
                    .next_child
                    .checked_add(1)
                    .ok_or(ResidentPortCallError::Badarg)?;
                if parent.next_child > 2 {
                    return Err(ResidentPortCallError::Badarg);
                }
            } else if self.root_complete {
                return Err(ResidentPortCallError::Badarg);
            } else {
                self.root_complete = true;
            }
            Ok(())
        }
    }

    impl OwnedTermVisitor for IodataVisitor {
        type Error = ResidentPortCallError;

        fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
            if !matches!(event, OwnedTermVisitEvent::End) && !self.value_allowed() {
                return Err(ResidentPortCallError::Badarg);
            }
            match event {
                OwnedTermVisitEvent::BeginCons => {
                    self.stack
                        .try_reserve(1)
                        .map_err(|_| ResidentPortCallError::SystemLimit)?;
                    self.stack.push(ConsFrame { next_child: 0 });
                    Ok(())
                }
                OwnedTermVisitEvent::End => {
                    let frame = self.stack.pop().ok_or(ResidentPortCallError::Badarg)?;
                    if frame.next_child != 2 {
                        return Err(ResidentPortCallError::Badarg);
                    }
                    self.complete_value()
                }
                OwnedTermVisitEvent::Nil => self.complete_value(),
                OwnedTermVisitEvent::Small(value)
                    if self.role_allows_byte() && (0..=255).contains(&value) =>
                {
                    self.bytes
                        .try_reserve(1)
                        .map_err(|_| ResidentPortCallError::SystemLimit)?;
                    self.bytes.push(value as u8);
                    self.complete_value()
                }
                OwnedTermVisitEvent::Binary {
                    bytes,
                    tail_bits: 0,
                } => {
                    if self.bytes.is_empty() {
                        self.bytes = bytes;
                    } else {
                        self.bytes
                            .try_reserve(bytes.len())
                            .map_err(|_| ResidentPortCallError::SystemLimit)?;
                        self.bytes.extend_from_slice(&bytes);
                    }
                    self.complete_value()
                }
                OwnedTermVisitEvent::Atom(_)
                | OwnedTermVisitEvent::Small(_)
                | OwnedTermVisitEvent::Float(_)
                | OwnedTermVisitEvent::BigInt { .. }
                | OwnedTermVisitEvent::Reference(_)
                | OwnedTermVisitEvent::Port(_)
                | OwnedTermVisitEvent::Pid(_)
                | OwnedTermVisitEvent::Binary { .. }
                | OwnedTermVisitEvent::BeginTuple { .. }
                | OwnedTermVisitEvent::BeginMap { .. }
                | OwnedTermVisitEvent::BeginFun(_)
                | OwnedTermVisitEvent::BeginNativeRecord(_) => Err(ResidentPortCallError::Badarg),
            }
        }
    }

    let mut visitor = IodataVisitor {
        bytes: Vec::new(),
        stack: Vec::new(),
        root_complete: false,
    };
    source
        .visit_consuming(&mut visitor)
        .map_err(|failure| match failure {
            OwnedTermVisitFailure::Visitor(error) => error,
            OwnedTermVisitFailure::Storage => ResidentPortCallError::SystemLimit,
            OwnedTermVisitFailure::Projection
            | OwnedTermVisitFailure::Resource
            | OwnedTermVisitFailure::PrivateTerm
            | OwnedTermVisitFailure::MagicReferenceSave(_) => ResidentPortCallError::Badarg,
        })?;
    if !visitor.root_complete || !visitor.stack.is_empty() {
        return Err(ResidentPortCallError::Badarg);
    }
    Ok(visitor.bytes)
}

/// Original driver bytes and exact outputv windows decoded from qualified
/// iodata. Windows include empty leaves until OTP's packing decision, then
/// omit empty entries from the actual callback vector.
#[doc(hidden)]
pub struct DecodedPortOutputVector {
    /// Complete original callback byte sequence.
    pub bytes: Vec<u8>,
    /// Nonempty callback windows, in original byte order.
    pub windows: Vec<dreamvm_term::RetainedBinaryRange>,
}

/// Decode TCP's actual outputv input without flattening its vector geometry.
/// OTP io.c uses SMALL_WRITE_VEC=16 and packs binary leaves smaller than
/// ERL_SMALL_IO_BIN_LIMIT=256 only when the unpacked vector reaches that bound.
/// erl_io_queue.c coalesces bytes, inline binaries and unaligned windows;
/// aligned leased binaries remain separate callback windows.
///
/// # Errors
/// Returns badarg for invalid iodata, or system_limit before any driver effect
/// if the original qualified traversal or callback storage cannot be admitted.
#[doc(hidden)]
pub fn decode_owned_port_output_vector(
    source: OwnedTerm,
) -> Result<DecodedPortOutputVector, ResidentPortCallError> {
    decode_owned_port_output_vector_inner(source, true)
}

/// Flatten qualified TCP `outputv` iodata without retaining binary range
/// windows when no port-trace session is active.
///
/// # Errors
/// Returns `badarg` for invalid iodata or `system_limit` on storage refusal.
#[doc(hidden)]
pub fn decode_owned_port_output_bytes(source: OwnedTerm) -> Result<Vec<u8>, ResidentPortCallError> {
    decode_owned_port_output_vector_inner(source, false).map(|decoded| decoded.bytes)
}

fn decode_owned_port_output_vector_inner(
    source: OwnedTerm,
    retain_windows: bool,
) -> Result<DecodedPortOutputVector, ResidentPortCallError> {
    use dreamvm_term::{
        OwnedTermBoundedVisitEvent as Event, OwnedTermBoundedVisitor, OwnedTermVisitCursor,
        OwnedTermVisitCursorProgress as Progress, OwnedTermVisitCursorRejection as Rejection,
        RetainedBinaryRange,
    };
    struct Window {
        start: usize,
        end: usize,
        retained: Option<RetainedBinaryRange>,
    }
    struct Visitor {
        bytes: Vec<u8>,
        windows: Vec<Window>,
        stack: Vec<u8>,
        retain_windows: bool,
        complete: bool,
    }
    impl Visitor {
        fn allowed(&self) -> bool {
            !self.complete && self.stack.last().is_none_or(|next| *next < 2)
        }
        fn finish_value(&mut self) -> Result<(), ResidentPortCallError> {
            if let Some(next) = self.stack.last_mut() {
                *next += 1;
                if *next > 2 {
                    return Err(ResidentPortCallError::Badarg);
                }
            } else if self.complete {
                return Err(ResidentPortCallError::Badarg);
            } else {
                self.complete = true;
            }
            Ok(())
        }
        fn append(
            &mut self,
            bytes: &[u8],
            retained: Option<RetainedBinaryRange>,
        ) -> Result<(), ResidentPortCallError> {
            let start = self.bytes.len();
            self.bytes
                .try_reserve(bytes.len())
                .map_err(|_| ResidentPortCallError::SystemLimit)?;
            self.bytes.extend_from_slice(bytes);
            if !self.retain_windows {
                return Ok(());
            }
            let end = self.bytes.len();
            if retained.is_none()
                && let Some(last) = self.windows.last_mut()
                && last.retained.is_none()
            {
                last.end = end;
            } else {
                self.windows
                    .try_reserve(1)
                    .map_err(|_| ResidentPortCallError::SystemLimit)?;
                self.windows.push(Window {
                    start,
                    end,
                    retained,
                });
            }
            Ok(())
        }
    }
    impl OwnedTermBoundedVisitor for Visitor {
        type Error = ResidentPortCallError;
        fn wants_retained_binary(&self) -> bool {
            true
        }
        fn retain_binary_with_source_alignment(
            &mut self,
            range: RetainedBinaryRange,
            byte_aligned: bool,
        ) -> Result<bool, Self::Error> {
            if !self.allowed() || !range.bit_len().is_multiple_of(8) {
                return Err(ResidentPortCallError::Badarg);
            }
            let retained = (self.retain_windows && byte_aligned && range.refc_info().is_some())
                .then(|| range.clone());
            self.append(range.bytes(), retained)?;
            self.finish_value()?;
            Ok(true)
        }
        fn visit(&mut self, event: Event) -> Result<(), Self::Error> {
            if !matches!(event, Event::End) && !self.allowed() {
                return Err(ResidentPortCallError::Badarg);
            }
            match event {
                Event::BeginCons => {
                    self.stack
                        .try_reserve(1)
                        .map_err(|_| ResidentPortCallError::SystemLimit)?;
                    self.stack.push(0);
                    Ok(())
                }
                Event::End => {
                    if self.stack.pop() != Some(2) {
                        return Err(ResidentPortCallError::Badarg);
                    }
                    self.finish_value()
                }
                Event::Nil => self.finish_value(),
                Event::Small(value)
                    if self.stack.last() == Some(&0) && (0..=255).contains(&value) =>
                {
                    self.append(&[value as u8], None)?;
                    self.finish_value()
                }
                _ => Err(ResidentPortCallError::Badarg),
            }
        }
    }
    let mut visitor = Visitor {
        bytes: Vec::new(),
        windows: Vec::new(),
        stack: Vec::new(),
        retain_windows,
        complete: false,
    };
    let mut cursor = OwnedTermVisitCursor::new(source);
    loop {
        match cursor.resume(&mut visitor, 64) {
            Ok(Progress::Pending { .. }) => {}
            Ok(Progress::NeedCapacity { required, .. }) => {
                cursor
                    .reserve_work_capacity(required)
                    .map_err(|_| ResidentPortCallError::SystemLimit)?;
            }
            Ok(Progress::Ready { .. }) => break,
            Err(failure) => {
                return Err(match failure.rejection {
                    Rejection::Visitor(error) => error,
                    Rejection::Storage => ResidentPortCallError::SystemLimit,
                    _ => ResidentPortCallError::Badarg,
                });
            }
        }
    }
    if !visitor.complete || !visitor.stack.is_empty() {
        return Err(ResidentPortCallError::Badarg);
    }
    if !retain_windows {
        return Ok(DecodedPortOutputVector {
            bytes: visitor.bytes,
            windows: Vec::new(),
        });
    }
    // OTP's non-debug MAX_SYSIOVEC_IOVLEN uses the sign-bit boundary of
    // SysIOVec.iov_len: size_t on Unix, unsigned long on Windows.
    #[cfg(not(windows))]
    const MAX_WINDOW: usize = 1usize << (usize::BITS - 1);
    #[cfg(windows)]
    const MAX_WINDOW: usize = 1usize << 31;
    let unpacked = visitor
        .windows
        .iter()
        .try_fold(0usize, |count, window| {
            count.checked_add(
                1 + usize::from(window.retained.is_some())
                    * ((window.end - window.start) / MAX_WINDOW),
            )
        })
        .ok_or(ResidentPortCallError::SystemLimit)?;
    let pack = unpacked >= 16;
    enum Part {
        Direct(RetainedBinaryRange),
        Copied(std::ops::Range<usize>),
    }
    let mut parts = Vec::new();
    let mut copied_bytes = Vec::new();
    let mut copied: Option<std::ops::Range<usize>> = None;
    for window in visitor.windows {
        if window.retained.is_none() || (pack && window.end - window.start < 256) {
            let start = copied_bytes.len();
            let bytes = &visitor.bytes[window.start..window.end];
            copied_bytes
                .try_reserve(bytes.len())
                .map_err(|_| ResidentPortCallError::SystemLimit)?;
            copied_bytes.extend_from_slice(bytes);
            if let Some(run) = copied.as_mut() {
                run.end = copied_bytes.len();
            } else {
                copied = Some(start..copied_bytes.len());
            }
            continue;
        }
        if let Some(run) = copied.take()
            && !run.is_empty()
        {
            parts
                .try_reserve(1)
                .map_err(|_| ResidentPortCallError::SystemLimit)?;
            parts.push(Part::Copied(run));
        }
        let range = window.retained.expect("qualified direct window");
        let mut start = 0;
        while start < range.bytes().len() {
            let len = (range.bytes().len() - start).min(MAX_WINDOW);
            let range = range
                .checked_driver_byte_subrange(start, len)
                .map_err(|_| ResidentPortCallError::SystemLimit)?;
            parts
                .try_reserve(1)
                .map_err(|_| ResidentPortCallError::SystemLimit)?;
            parts.push(Part::Direct(range));
            start += len;
        }
    }
    if let Some(run) = copied
        && !run.is_empty()
    {
        parts
            .try_reserve(1)
            .map_err(|_| ResidentPortCallError::SystemLimit)?;
        parts.push(Part::Copied(run));
    }
    let arena = if copied_bytes.is_empty() {
        None
    } else {
        Some(
            RetainedBinaryRange::try_from_driver_copied_bytes(copied_bytes)
                .map_err(|_| ResidentPortCallError::SystemLimit)?,
        )
    };
    let mut windows = Vec::new();
    for part in parts {
        match part {
            Part::Direct(range) => {
                windows
                    .try_reserve(1)
                    .map_err(|_| ResidentPortCallError::SystemLimit)?;
                windows.push(range);
            }
            Part::Copied(run) => {
                let mut start = run.start;
                while start < run.end {
                    let len = (run.end - start).min(MAX_WINDOW);
                    let range = arena
                        .as_ref()
                        .expect("a nonempty copied run retains its original arena")
                        .checked_driver_byte_subrange(start, len)
                        .map_err(|_| ResidentPortCallError::SystemLimit)?;
                    windows
                        .try_reserve(1)
                        .map_err(|_| ResidentPortCallError::SystemLimit)?;
                    windows.push(range);
                    start += len;
                }
            }
        }
    }
    Ok(DecodedPortOutputVector {
        bytes: visitor.bytes,
        windows,
    })
}

/// Consume one detached `port_command/3` option list.
///
/// The process-term lender is closed before this traversal. The visitor owns
/// the exact option source and retains only the two scalar policy bits, so no
/// list node or atom handle crosses into the port-table transaction.
#[doc(hidden)]
pub fn decode_owned_port_command_policy(
    source: OwnedTerm,
) -> Result<ResidentPortCommandPolicy, ResidentPortCallError> {
    #[derive(Clone, Copy)]
    struct ConsFrame {
        next_child: u8,
    }

    struct PolicyVisitor {
        policy: ResidentPortCommandPolicy,
        stack: Vec<ConsFrame>,
        root_complete: bool,
    }

    impl PolicyVisitor {
        fn value_allowed(&self) -> bool {
            !self.root_complete && self.stack.last().is_none_or(|frame| frame.next_child < 2)
        }

        fn complete_value(&mut self) -> Result<(), ResidentPortCallError> {
            if let Some(parent) = self.stack.last_mut() {
                parent.next_child = parent
                    .next_child
                    .checked_add(1)
                    .ok_or(ResidentPortCallError::Badarg)?;
                if parent.next_child > 2 {
                    return Err(ResidentPortCallError::Badarg);
                }
            } else if self.root_complete {
                return Err(ResidentPortCallError::Badarg);
            } else {
                self.root_complete = true;
            }
            Ok(())
        }
    }

    impl OwnedTermVisitor for PolicyVisitor {
        type Error = ResidentPortCallError;

        fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
            if !matches!(event, OwnedTermVisitEvent::End) && !self.value_allowed() {
                return Err(ResidentPortCallError::Badarg);
            }
            match event {
                OwnedTermVisitEvent::BeginCons => {
                    if matches!(self.stack.last(), Some(ConsFrame { next_child: 0 })) {
                        return Err(ResidentPortCallError::Badarg);
                    }
                    self.stack
                        .try_reserve(1)
                        .map_err(|_| ResidentPortCallError::SystemLimit)?;
                    self.stack.push(ConsFrame { next_child: 0 });
                    Ok(())
                }
                OwnedTermVisitEvent::End => {
                    let frame = self.stack.pop().ok_or(ResidentPortCallError::Badarg)?;
                    if frame.next_child != 2 {
                        return Err(ResidentPortCallError::Badarg);
                    }
                    self.complete_value()
                }
                OwnedTermVisitEvent::Nil => {
                    if matches!(self.stack.last(), Some(ConsFrame { next_child: 0 })) {
                        return Err(ResidentPortCallError::Badarg);
                    }
                    self.complete_value()
                }
                OwnedTermVisitEvent::Atom(option)
                    if matches!(self.stack.last(), Some(ConsFrame { next_child: 0 })) =>
                {
                    match option.as_str() {
                        "force" => self.policy.force = true,
                        "nosuspend" => self.policy.nosuspend = true,
                        _ => return Err(ResidentPortCallError::Badarg),
                    }
                    self.complete_value()
                }
                OwnedTermVisitEvent::Atom(_)
                | OwnedTermVisitEvent::Small(_)
                | OwnedTermVisitEvent::Float(_)
                | OwnedTermVisitEvent::BigInt { .. }
                | OwnedTermVisitEvent::Reference(_)
                | OwnedTermVisitEvent::Port(_)
                | OwnedTermVisitEvent::Pid(_)
                | OwnedTermVisitEvent::Binary { .. }
                | OwnedTermVisitEvent::BeginTuple { .. }
                | OwnedTermVisitEvent::BeginMap { .. }
                | OwnedTermVisitEvent::BeginFun(_)
                | OwnedTermVisitEvent::BeginNativeRecord(_) => Err(ResidentPortCallError::Badarg),
            }
        }
    }

    let mut visitor = PolicyVisitor {
        policy: ResidentPortCommandPolicy::default(),
        stack: Vec::new(),
        root_complete: false,
    };
    source
        .visit_consuming(&mut visitor)
        .map_err(|failure| match failure {
            OwnedTermVisitFailure::Visitor(error) => error,
            OwnedTermVisitFailure::Storage => ResidentPortCallError::SystemLimit,
            OwnedTermVisitFailure::Projection
            | OwnedTermVisitFailure::Resource
            | OwnedTermVisitFailure::PrivateTerm
            | OwnedTermVisitFailure::MagicReferenceSave(_) => ResidentPortCallError::Badarg,
        })?;
    if !visitor.root_complete || !visitor.stack.is_empty() {
        return Err(ResidentPortCallError::Badarg);
    }
    Ok(visitor.policy)
}

/// Host-owned value shape used only while decoding `open_port/2`.
///
/// This is not a VM term representation. It is a short-lived semantic tree
/// built after both resident arguments have been detached and the process-term
/// read has ended.
enum OwnedPortOpenValue {
    Atom(Atom),
    Small(i64),
    BigInt {
        sign: FragmentBigIntSign,
        limbs: Box<[u64]>,
    },
    Binary(Vec<u8>),
    Nil,
    Cons(Box<[OwnedPortOpenValue; 2]>),
    Tuple(Vec<OwnedPortOpenValue>),
}

impl OwnedPortOpenValue {
    fn is_leaf(&self) -> bool {
        !matches!(self, Self::Cons(_) | Self::Tuple(_))
    }
}

/// Dropping the compiler-generated way recurses once per cons cell, and the
/// tree is as long as the Erlang list it came from. Detach children onto a
/// worklist instead so the depth of the drop is constant.
impl Drop for OwnedPortOpenValue {
    fn drop(&mut self) {
        let has_nested_children = match self {
            Self::Cons(pair) => !(pair[0].is_leaf() && pair[1].is_leaf()),
            Self::Tuple(fields) => !fields.iter().all(Self::is_leaf),
            _ => false,
        };
        if !has_nested_children {
            return;
        }
        let mut pending = vec![std::mem::replace(self, Self::Nil)];
        while let Some(mut value) = pending.pop() {
            match &mut value {
                Self::Cons(pair) => {
                    for child in pair.iter_mut().filter(|child| !child.is_leaf()) {
                        pending.push(std::mem::replace(child, Self::Nil));
                    }
                }
                Self::Tuple(fields) => {
                    for child in fields.iter_mut().filter(|child| !child.is_leaf()) {
                        pending.push(std::mem::replace(child, Self::Nil));
                    }
                }
                _ => {}
            }
        }
    }
}

enum OwnedPortOpenFrame {
    Cons(Vec<OwnedPortOpenValue>),
    Tuple {
        arity: usize,
        fields: Vec<OwnedPortOpenValue>,
    },
}

struct OwnedPortOpenVisitor {
    stack: Vec<OwnedPortOpenFrame>,
    root: Option<OwnedPortOpenValue>,
}

impl OwnedPortOpenVisitor {
    fn push_value(&mut self, value: OwnedPortOpenValue) -> Result<(), ResidentPortCallError> {
        match self.stack.last_mut() {
            Some(OwnedPortOpenFrame::Cons(values)) => {
                if values.len() >= 2 {
                    return Err(ResidentPortCallError::Badarg);
                }
                values.push(value);
            }
            Some(OwnedPortOpenFrame::Tuple { arity, fields }) => {
                if fields.len() >= *arity {
                    return Err(ResidentPortCallError::Badarg);
                }
                fields.push(value);
            }
            None if self.root.is_none() => self.root = Some(value),
            None => return Err(ResidentPortCallError::Badarg),
        }
        Ok(())
    }
}

impl OwnedTermVisitor for OwnedPortOpenVisitor {
    type Error = ResidentPortCallError;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermVisitEvent::BeginCons => {
                let mut values = Vec::new();
                values
                    .try_reserve_exact(2)
                    .map_err(|_| ResidentPortCallError::SystemLimit)?;
                self.stack
                    .try_reserve(1)
                    .map_err(|_| ResidentPortCallError::SystemLimit)?;
                self.stack.push(OwnedPortOpenFrame::Cons(values));
            }
            OwnedTermVisitEvent::BeginTuple { arity } => {
                let mut fields = Vec::new();
                fields
                    .try_reserve_exact(arity)
                    .map_err(|_| ResidentPortCallError::SystemLimit)?;
                self.stack
                    .try_reserve(1)
                    .map_err(|_| ResidentPortCallError::SystemLimit)?;
                self.stack.push(OwnedPortOpenFrame::Tuple { arity, fields });
            }
            OwnedTermVisitEvent::End => {
                let frame = self.stack.pop().ok_or(ResidentPortCallError::Badarg)?;
                let value = match frame {
                    OwnedPortOpenFrame::Cons(values) if values.len() == 2 => {
                        let Ok(children) = values.into_boxed_slice().try_into() else {
                            unreachable!("validated cons pair");
                        };
                        OwnedPortOpenValue::Cons(children)
                    }
                    OwnedPortOpenFrame::Tuple { arity, fields } if fields.len() == arity => {
                        OwnedPortOpenValue::Tuple(fields)
                    }
                    _ => return Err(ResidentPortCallError::Badarg),
                };
                self.push_value(value)?;
            }
            OwnedTermVisitEvent::Atom(atom) => {
                self.push_value(OwnedPortOpenValue::Atom(atom))?;
            }
            OwnedTermVisitEvent::Small(value) => {
                self.push_value(OwnedPortOpenValue::Small(value))?;
            }
            OwnedTermVisitEvent::BigInt { sign, limbs } => {
                self.push_value(OwnedPortOpenValue::BigInt { sign, limbs })?;
            }
            OwnedTermVisitEvent::Nil => self.push_value(OwnedPortOpenValue::Nil)?,
            OwnedTermVisitEvent::Binary {
                bytes,
                tail_bits: 0,
            } => self.push_value(OwnedPortOpenValue::Binary(bytes))?,
            OwnedTermVisitEvent::Float(_)
            | OwnedTermVisitEvent::Reference(_)
            | OwnedTermVisitEvent::Port(_)
            | OwnedTermVisitEvent::Pid(_)
            | OwnedTermVisitEvent::Binary { .. }
            | OwnedTermVisitEvent::BeginMap { .. }
            | OwnedTermVisitEvent::BeginFun(_)
            | OwnedTermVisitEvent::BeginNativeRecord(_) => {
                return Err(ResidentPortCallError::Badarg);
            }
        }
        Ok(())
    }
}

fn decode_owned_port_open_value(
    source: OwnedTerm,
) -> Result<OwnedPortOpenValue, ResidentPortCallError> {
    let mut visitor = OwnedPortOpenVisitor {
        stack: Vec::new(),
        root: None,
    };
    source
        .visit_consuming(&mut visitor)
        .map_err(|failure| match failure {
            OwnedTermVisitFailure::Visitor(error) => error,
            OwnedTermVisitFailure::Storage => ResidentPortCallError::SystemLimit,
            OwnedTermVisitFailure::Projection
            | OwnedTermVisitFailure::Resource
            | OwnedTermVisitFailure::PrivateTerm
            | OwnedTermVisitFailure::MagicReferenceSave(_) => ResidentPortCallError::Badarg,
        })?;
    if !visitor.stack.is_empty() {
        return Err(ResidentPortCallError::Badarg);
    }
    visitor.root.ok_or(ResidentPortCallError::Badarg)
}

fn owned_port_open_string(value: &OwnedPortOpenValue) -> Result<String, ResidentPortCallError> {
    match value {
        OwnedPortOpenValue::Binary(bytes) => {
            let mut copied = Vec::new();
            copied
                .try_reserve_exact(bytes.len())
                .map_err(|_| ResidentPortCallError::SystemLimit)?;
            copied.extend_from_slice(bytes);
            String::from_utf8(copied).map_err(|_| ResidentPortCallError::Badarg)
        }
        value => {
            let mut bytes = Vec::new();
            let mut cursor = value;
            loop {
                match cursor {
                    OwnedPortOpenValue::Nil => break,
                    OwnedPortOpenValue::Cons(pair) => {
                        let OwnedPortOpenValue::Small(byte) = &pair[0] else {
                            return Err(ResidentPortCallError::Badarg);
                        };
                        let byte =
                            u8::try_from(*byte).map_err(|_| ResidentPortCallError::Badarg)?;
                        bytes
                            .try_reserve(1)
                            .map_err(|_| ResidentPortCallError::SystemLimit)?;
                        bytes.push(byte);
                        cursor = &pair[1];
                    }
                    _ => return Err(ResidentPortCallError::Badarg),
                }
            }
            String::from_utf8(bytes).map_err(|_| ResidentPortCallError::Badarg)
        }
    }
}

fn owned_port_open_string_copy(value: &str) -> Result<String, ResidentPortCallError> {
    let mut copied = String::new();
    copied
        .try_reserve_exact(value.len())
        .map_err(|_| ResidentPortCallError::SystemLimit)?;
    copied.push_str(value);
    Ok(copied)
}

fn owned_port_open_command_string(
    value: &OwnedPortOpenValue,
) -> Result<String, ResidentPortCallError> {
    match value {
        OwnedPortOpenValue::Atom(atom) => owned_port_open_string_copy(atom.as_str()),
        _ => owned_port_open_string(value),
    }
}

fn owned_port_open_list(
    value: &OwnedPortOpenValue,
) -> Result<Vec<&OwnedPortOpenValue>, ResidentPortCallError> {
    let mut values = Vec::new();
    let mut cursor = value;
    loop {
        match cursor {
            OwnedPortOpenValue::Nil => return Ok(values),
            OwnedPortOpenValue::Cons(pair) => {
                values
                    .try_reserve(1)
                    .map_err(|_| ResidentPortCallError::SystemLimit)?;
                values.push(&pair[0]);
                cursor = &pair[1];
            }
            _ => return Err(ResidentPortCallError::Badarg),
        }
    }
}

fn owned_port_open_env(
    value: &OwnedPortOpenValue,
) -> Result<Vec<(String, Option<String>)>, ResidentPortCallError> {
    let entries = owned_port_open_list(value)?;
    let mut env = Vec::new();
    env.try_reserve(entries.len())
        .map_err(|_| ResidentPortCallError::SystemLimit)?;
    for entry in entries {
        let OwnedPortOpenValue::Tuple(fields) = entry else {
            return Err(ResidentPortCallError::Badarg);
        };
        let [key, value] = fields.as_slice() else {
            return Err(ResidentPortCallError::Badarg);
        };
        let key = owned_port_open_string(key)?;
        if key.contains('=') || key.contains('\0') {
            return Err(ResidentPortCallError::Badarg);
        }
        let value = match value {
            OwnedPortOpenValue::Nil => None,
            OwnedPortOpenValue::Atom(atom) if atom.as_str() == "false" => None,
            _ => {
                let value = owned_port_open_string(value)?;
                if value.contains('\0') {
                    return Err(ResidentPortCallError::Badarg);
                }
                Some(value)
            }
        };
        env.push((key, value));
    }
    Ok(env)
}

fn owned_port_open_uint(value: &OwnedPortOpenValue) -> Option<u64> {
    match value {
        OwnedPortOpenValue::Small(value) => u64::try_from(*value).ok(),
        OwnedPortOpenValue::BigInt {
            sign: FragmentBigIntSign::Positive,
            limbs,
        } if limbs.len() == 1 => Some(limbs[0]),
        _ => None,
    }
}

fn owned_port_open_busy_limits(
    value: &OwnedPortOpenValue,
) -> Result<crate::BusyLimits, ResidentPortCallError> {
    if let OwnedPortOpenValue::Atom(atom) = value {
        return if atom.as_str() == "disabled" {
            Ok(crate::BusyLimits::DISABLED)
        } else {
            Err(ResidentPortCallError::Badarg)
        };
    }
    let OwnedPortOpenValue::Tuple(fields) = value else {
        return Err(ResidentPortCallError::Badarg);
    };
    let [low, high] = fields.as_slice() else {
        return Err(ResidentPortCallError::Badarg);
    };
    let low = owned_port_open_uint(low).ok_or(ResidentPortCallError::Badarg)?;
    let high = owned_port_open_uint(high).ok_or(ResidentPortCallError::Badarg)?;
    let max = u64::MAX - 1;
    if !(1..=max).contains(&low) || !(1..=max).contains(&high) {
        return Err(ResidentPortCallError::Badarg);
    }
    Ok(crate::BusyLimits {
        low: low.min(high),
        high,
    })
}

fn parse_trace_ip_drv_command(command: &str) -> Option<(u16, usize, bool)> {
    let mut fields = command.split_whitespace();
    if fields.next() != Some("trace_ip_drv") {
        return None;
    }
    // OTP's `sscanf(..., "%d %d %d")` reads signed C ints, then the
    // driver rejects negative port/queue values and flags outside 0..3.
    let listen_port = fields.next()?.parse::<i32>().ok()?;
    let queue_size = fields.next()?.parse::<i32>().ok()?;
    let flags = fields.next()?.parse::<i32>().ok()?;
    let listen_port = u16::try_from(listen_port).ok()?;
    let queue_size = usize::try_from(queue_size).ok()?;
    if !(0..=3).contains(&flags) {
        return None;
    }
    Some((listen_port, queue_size, flags & 2 != 0))
}

/// Decode detached `open_port/2` arguments after the lexical resident read.
///
/// Every potentially growing string, option list, and argument cohort is built
/// from immutable owned sources. No allocator call occurs while a
/// `ProcessTermContext` view is live.
#[doc(hidden)]
pub fn decode_owned_port_open(
    name_source: OwnedTerm,
    options_source: OwnedTerm,
) -> Result<ResidentPortOpen, ResidentPortOpenError> {
    use crate::{Direction, PacketMode, PortConfig, SpawnIo};

    #[derive(Clone, Copy, Eq, PartialEq)]
    enum NameKind {
        Spawn,
        SpawnDriver,
        SpawnExecutable,
        FileDescriptor,
    }

    let map_decode = |error: ResidentPortCallError, invalid| match error {
        ResidentPortCallError::SystemLimit => ResidentPortOpenError::SystemLimit,
        ResidentPortCallError::NoProc
        | ResidentPortCallError::Badarg
        | ResidentPortCallError::Notsup => invalid,
    };
    // OTP parses every setting before it inspects PortName. A malformed
    // option therefore returns badopt even when the name is also invalid.
    let options = decode_owned_port_open_value(options_source)
        .map_err(|error| map_decode(error, ResidentPortOpenError::Badopt))?;
    let mut config = PortConfig::default();
    let mut read = false;
    let mut write = false;
    let mut line_set = false;
    let mut packet_set = false;
    let mut busy_limits_port_set = false;
    let mut saw_argv = false;
    let mut cd_value = None;
    for option in owned_port_open_list(&options)
        .map_err(|error| map_decode(error, ResidentPortOpenError::Badopt))?
    {
        match option {
            OwnedPortOpenValue::Atom(atom) => match atom.as_str() {
                "binary" => config.binary_mode = true,
                "eof" => config.eof = true,
                "exit_status" => config.exit_status = true,
                "line" => {
                    config.packet = PacketMode::Line(512);
                    line_set = true;
                }
                "stream" | "hide" | "overlapped_io" => {}
                "in" => read = true,
                "out" => write = true,
                "stderr_to_stdout" => config.stderr_to_stdout = true,
                "use_stdio" => config.spawn_io = SpawnIo::Stdio,
                "nouse_stdio" => config.spawn_io = SpawnIo::FileDescriptors3And4,
                _ => return Err(ResidentPortOpenError::Badopt),
            },
            OwnedPortOpenValue::Tuple(fields) if fields.len() == 2 => {
                let OwnedPortOpenValue::Atom(key) = &fields[0] else {
                    return Err(ResidentPortOpenError::Badopt);
                };
                match key.as_str() {
                    "args" => {
                        let args = owned_port_open_list(&fields[1])
                            .map_err(|error| map_decode(error, ResidentPortOpenError::Badopt))?;
                        saw_argv = true;
                        config.args.clear();
                        config
                            .args
                            .try_reserve(args.len())
                            .map_err(|_| ResidentPortOpenError::SystemLimit)?;
                        for arg in args {
                            config
                                .args
                                .push(owned_port_open_string(arg).map_err(|error| {
                                    map_decode(error, ResidentPortOpenError::Badopt)
                                })?);
                        }
                    }
                    "arg0" => {
                        saw_argv = true;
                        config.arg0 =
                            Some(owned_port_open_string(&fields[1]).map_err(|error| {
                                map_decode(error, ResidentPortOpenError::Badopt)
                            })?);
                    }
                    "cd" => cd_value = Some(&fields[1]),
                    "env" => {
                        // A later env option replaces the earlier merge.
                        config.env = owned_port_open_env(&fields[1])
                            .map_err(|error| map_decode(error, ResidentPortOpenError::Badopt))?;
                    }
                    "busy_limits_port" => {
                        busy_limits_port_set = true;
                        config.busy_limits_port = owned_port_open_busy_limits(&fields[1])
                            .map_err(|error| map_decode(error, ResidentPortOpenError::Badopt))?;
                    }
                    "busy_limits_msgq" => {
                        // The selected port has no separate task message queue.
                        owned_port_open_busy_limits(&fields[1])
                            .map_err(|error| map_decode(error, ResidentPortOpenError::Badopt))?;
                    }
                    "packet" => {
                        let OwnedPortOpenValue::Small(value) = fields[1] else {
                            return Err(ResidentPortOpenError::Badopt);
                        };
                        config.packet = match value {
                            1 => PacketMode::N1,
                            2 => PacketMode::N2,
                            4 => PacketMode::N4,
                            _ => return Err(ResidentPortOpenError::Badopt),
                        };
                        packet_set = true;
                    }
                    "line" => {
                        let OwnedPortOpenValue::Small(value) = fields[1] else {
                            return Err(ResidentPortOpenError::Badopt);
                        };
                        let value = usize::try_from(value)
                            .ok()
                            .filter(|value| *value > 0)
                            .ok_or(ResidentPortOpenError::Badopt)?;
                        config.packet = PacketMode::Line(value);
                        line_set = true;
                    }
                    "parallelism" => match &fields[1] {
                        OwnedPortOpenValue::Atom(value)
                            if matches!(value.as_str(), "true" | "false") =>
                        {
                            config.parallelism = value.as_str() == "true";
                        }
                        _ => return Err(ResidentPortOpenError::Badopt),
                    },
                    _ => return Err(ResidentPortOpenError::Badopt),
                }
            }
            _ => return Err(ResidentPortOpenError::Badopt),
        }
    }
    if (line_set && packet_set)
        || (config.stderr_to_stdout && matches!(config.spawn_io, SpawnIo::FileDescriptors3And4))
    {
        return Err(ResidentPortOpenError::Badopt);
    }
    let name = decode_owned_port_open_value(name_source)
        .map_err(|error| map_decode(error, ResidentPortOpenError::Badarg))?;
    let OwnedPortOpenValue::Tuple(name_fields) = &name else {
        return Err(ResidentPortOpenError::Badarg);
    };
    let (kind, command, input, output) = match name_fields.as_slice() {
        [OwnedPortOpenValue::Atom(tag), value]
            if matches!(tag.as_str(), "spawn" | "spawn_driver" | "spawn_executable") =>
        {
            (
                match tag.as_str() {
                    "spawn" => NameKind::Spawn,
                    "spawn_driver" => NameKind::SpawnDriver,
                    _ => NameKind::SpawnExecutable,
                },
                owned_port_open_command_string(value)
                    .map_err(|error| map_decode(error, ResidentPortOpenError::Badarg))?,
                0,
                0,
            )
        }
        [
            OwnedPortOpenValue::Atom(tag),
            OwnedPortOpenValue::Small(input),
            OwnedPortOpenValue::Small(output),
        ] if tag.as_str() == "fd" => (NameKind::FileDescriptor, String::new(), *input, *output),
        _ => return Err(ResidentPortOpenError::Badarg),
    };
    if saw_argv && kind != NameKind::SpawnExecutable {
        return Err(ResidentPortOpenError::Badarg);
    }
    if kind == NameKind::FileDescriptor && config.exit_status {
        return Err(ResidentPortOpenError::Badarg);
    }
    if let Some(cd) = cd_value {
        config.cd = Some(
            owned_port_open_string(cd)
                .map_err(|error| map_decode(error, ResidentPortOpenError::Badarg))?,
        );
    }
    if matches!(kind, NameKind::Spawn | NameKind::SpawnDriver)
        && command.split(' ').next() == Some("trace_file_drv")
    {
        let spec = crate::file_tracer::parse_trace_file_drv_command(&command)
            .ok_or(ResidentPortOpenError::Badarg)?;
        if config.exit_status || busy_limits_port_set {
            return Err(ResidentPortOpenError::Badarg);
        }
        config.name = command;
        return Ok(ResidentPortOpen::FileTracer { config, spec });
    }
    let linked_name = command.split(' ').next();
    if matches!(kind, NameKind::Spawn | NameKind::SpawnDriver) {
        let linked = match linked_name {
            Some("ram_file_drv") => Some(None),
            Some("tcp_inet") => Some(Some(dreamvm_bif_inet::InetDriverProtocol::Tcp)),
            Some("udp_inet") => Some(Some(dreamvm_bif_inet::InetDriverProtocol::Udp)),
            _ => None,
        };
        if let Some(linked) = linked {
            if config.exit_status || busy_limits_port_set {
                return Err(ResidentPortOpenError::Badarg);
            }
            return Ok(match linked {
                None => ResidentPortOpen::RamFile {
                    parallelism: config.parallelism,
                    binary_mode: config.binary_mode,
                    name: command,
                },
                Some(protocol) => ResidentPortOpen::InetDriver {
                    parallelism: config.parallelism,
                    protocol,
                    binary_mode: config.binary_mode,
                    name: command,
                },
            });
        }
        // OTP never falls back to the shell for the explicit linked-driver
        // spelling, even when the named driver is absent.
        if kind == NameKind::SpawnDriver {
            return Err(ResidentPortOpenError::Badarg);
        }
    }
    if kind == NameKind::Spawn && command.starts_with("trace_ip_drv") {
        let (listen_port, queue_size, fill_always) =
            parse_trace_ip_drv_command(&command).ok_or(ResidentPortOpenError::Badarg)?;
        return Ok(ResidentPortOpen::IpTracer {
            parallelism: config.parallelism,
            listen_port,
            queue_size,
            fill_always,
            name: command,
        });
    }
    match kind {
        NameKind::Spawn => {
            config.name = owned_port_open_string_copy(&command)
                .map_err(|error| map_decode(error, ResidentPortOpenError::Badarg))?;
            config.program = owned_port_open_string_copy("/bin/sh")
                .map_err(|error| map_decode(error, ResidentPortOpenError::Badarg))?;
            config
                .args
                .try_reserve_exact(2)
                .map_err(|_| ResidentPortOpenError::SystemLimit)?;
            config.args.push(
                owned_port_open_string_copy("-c")
                    .map_err(|error| map_decode(error, ResidentPortOpenError::Badarg))?,
            );
            config.args.push(
                owned_port_open_string_copy(&command)
                    .map_err(|error| map_decode(error, ResidentPortOpenError::Badarg))?,
            );
        }
        NameKind::SpawnExecutable => {
            config.name = owned_port_open_string_copy(&command)
                .map_err(|error| map_decode(error, ResidentPortOpenError::Badarg))?;
            config.program = owned_port_open_string_copy(&command)
                .map_err(|error| map_decode(error, ResidentPortOpenError::Badarg))?;
        }
        NameKind::SpawnDriver => unreachable!("handled before process configuration"),
        NameKind::FileDescriptor => {
            config.name = owned_port_open_string_copy("fd")
                .map_err(|error| map_decode(error, ResidentPortOpenError::Badarg))?;
            config.program = owned_port_open_string_copy("fd")
                .map_err(|error| map_decode(error, ResidentPortOpenError::Badarg))?;
        }
    }
    config.direction = match (read, write) {
        (true, false) => Direction::ReadOnly,
        (false, true) => Direction::WriteOnly,
        _ => Direction::ReadWrite,
    };
    Ok(match kind {
        NameKind::Spawn | NameKind::SpawnExecutable => ResidentPortOpen::Spawn(config),
        NameKind::SpawnDriver => unreachable!("handled before process configuration"),
        NameKind::FileDescriptor => ResidentPortOpen::FileDescriptor {
            input,
            output,
            config,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::{OwnedPortOpenValue, parse_trace_ip_drv_command};

    /// A list as long as the Erlang list it was decoded from must drop without
    /// recursing once per cell: scheduler stacks are finite and an overflow
    /// aborts the whole VM.
    #[test]
    fn dropping_a_very_long_or_deeply_nested_open_value_does_not_recurse() {
        const CELLS: usize = 1_000_000;
        let mut long = OwnedPortOpenValue::Nil;
        let mut deep = OwnedPortOpenValue::Nil;
        for _ in 0..CELLS {
            long = OwnedPortOpenValue::Cons(Box::new([OwnedPortOpenValue::Small(1), long]));
            deep = OwnedPortOpenValue::Cons(Box::new([deep, OwnedPortOpenValue::Nil]));
        }
        std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                drop(long);
                drop(deep);
            })
            .expect("the small-stack thread starts")
            .join()
            .expect("both values drop on a small stack");
    }

    #[test]
    fn selected_ip_tracer_recognition_matches_the_default_driver_parser() {
        for valid in ["trace_ip_drv 0 1 2", "trace_ip_drv 65535 0 3"] {
            assert!(parse_trace_ip_drv_command(valid).is_some(), "{valid}");
        }
        for malformed in [
            "trace_ip_drv",
            "trace_ip_drv -1 1 2",
            "trace_ip_drv 65536 1 2",
            "trace_ip_drv 1 -1 2",
            "trace_ip_drv 1 1 -1",
            "trace_ip_drv 1 1 4",
            "trace_ip_drv 1 1 2147483648",
            "other 1 1 2",
        ] {
            assert!(
                parse_trace_ip_drv_command(malformed).is_none(),
                "{malformed}"
            );
        }
    }
}

/// One supported `port_info/2` selector.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum ResidentPortInfoItem {
    Connected,
    Id,
    Name,
    OsPid,
    RegisteredName,
    Links,
    Monitors,
    MonitoredBy,
    Input,
    Output,
    Memory,
    QueueSize,
    Parallelism,
    Locking,
}

/// Allocation-complete selected metadata for one live port.
///
/// The name is retained only when the requested item set needs it. Every
/// other field is scalar or identity-valued, so item-specific queries avoid
/// copying an unrelated command string merely to prove that the port is live.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub struct ResidentPortInfoSnapshot {
    pub parallelism: bool,
    pub id: Port,
    pub owner: Pid,
    pub links: Vec<Pid>,
    pub name: Option<String>,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub queue_bytes: u64,
    pub os_pid: Option<u32>,
}

/// Decoded options for a port demonitor.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[doc(hidden)]
pub struct ResidentPortDemonitorOptions {
    pub flush: bool,
    pub info: bool,
}

/// One allocation-free decoded `Port ! Message` operation.
#[derive(Clone, Debug)]
#[doc(hidden)]
pub enum ResidentPortBang {
    /// `{Connected, {command, Iodata}}`; the upper frame detaches the nested
    /// iodata role only after the lexical read closes.
    Command { connected: Pid },
    /// `{Sender, close}`.
    Close { connected: Pid },
    /// `{Sender, {connect, NewOwner}}`.
    Connect { connected: Pid, new_owner: Pid },
    /// Any other port message, which selects OTP's `badsig` behavior.
    BadSignal,
}

/// One complete selected lexical port call.
///
/// This protocol contains no execution word, unqualified raw word,
/// or table borrow. `Close` and `Exit` are only decoded intentions; the upper
/// settlement frame must keep `PreparedPortClose<'_>` borrowed from the exact
/// `PortTable` until commit.
#[doc(hidden)]
#[must_use = "a resident port call must settle exactly once"]
#[allow(clippy::large_enum_variant)]
pub enum ResidentPortCall {
    Ports,
    Open {
        owner: Pid,
        target: ResidentPortOpen,
    },
    Command {
        port: Port,
        data: Vec<u8>,
        policy: ResidentPortCommandPolicy,
        return_role: ResidentPortReturnRole,
    },
    Close {
        port: Port,
    },
    Connect {
        port: Port,
        new_owner: Pid,
    },
    Info {
        port: Port,
        item: Option<ResidentPortInfoItem>,
        registered_name: Option<AtomIndex>,
    },
    GetData {
        port: Port,
    },
    SetData {
        port: Port,
        source: OwnedTerm,
    },
    Monitor {
        port: Port,
        registered_name: Option<AtomIndex>,
    },
    Demonitor {
        reference: Ref,
        options: ResidentPortDemonitorOptions,
    },
    Link {
        port: Port,
    },
    Unlink {
        port: Port,
    },
    Exit {
        port: Port,
        reason: OwnedTerm,
    },
}

impl ResidentPortCall {
    /// Retire an uncommitted lexical call after all owner borrows are restored.
    ///
    /// Calls carrying opaque data, send returns, or exit reasons may own an
    /// immutable term source. The upper dispatcher retains the returned panic
    /// payload in its chronological containment path instead of unwinding
    /// through process or port-table authority.
    ///
    /// # Errors
    ///
    /// Returns a contained panic payload if a retained source panics on drop.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// Destination build inputs produced by a selected port call.
#[doc(hidden)]
#[must_use = "a port build plan must build or retire its retained sources"]
pub enum ResidentPortBuildPlan {
    /// Unordered live-port identity list for `ports/0`.
    Ports(Vec<Port>),
    /// Complete or item-specific metadata for a live port.
    Info {
        snapshot: Option<ResidentPortInfoSnapshot>,
        item: Option<ResidentPortInfoItem>,
        registered_name: Option<AtomIndex>,
        monitored_by: Vec<Pid>,
    },
    /// Immutable selected value for `port_get_data/1`.
    Data(SelectedPortDataSnapshot),
}

impl ResidentPortBuildPlan {
    /// Retire a destination plan which did not publish.
    ///
    /// # Errors
    ///
    /// Returns a contained panic payload if a retained source panics on drop.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// Root-safe effect whose mutation and publication share one upper frame.
#[doc(hidden)]
#[must_use = "a port effect must commit or retire"]
pub enum ResidentPortEffectPlan {
    Close {
        port: Port,
    },
    Connect {
        port: Port,
        new_owner: Pid,
    },
    SetData {
        port: Port,
        source: OwnedTerm,
    },
    Monitor {
        port: Port,
        registered_name: Option<AtomIndex>,
    },
    Demonitor {
        reference: Ref,
        options: ResidentPortDemonitorOptions,
    },
    Link {
        port: Port,
    },
    Unlink {
        port: Port,
    },
    Exit {
        port: Port,
        reason: OwnedTerm,
    },
}

impl ResidentPortEffectPlan {
    /// Retire one prepared effect after restoring every borrowed authority.
    ///
    /// # Errors
    ///
    /// Returns a contained panic payload if a retained source panics on drop.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// Purpose-neutral settlement selected after one resident port body runs.
#[doc(hidden)]
#[must_use = "a resident port settlement must publish exactly one terminal"]
pub enum ResidentPortSettlementPlan {
    Bool(bool),
    Atom(Atom),
    Port(Port),
    Ref(Ref),
    Argument(u16),
    Build(ResidentPortBuildPlan),
    Write {
        outcome: SelectedPortWriteOutcome,
        suspended: bool,
        /// Exact lexical terminal selected before write admission.
        return_role: ResidentPortReturnRole,
    },
    Effect(ResidentPortEffectPlan),
}

impl ResidentPortSettlementPlan {
    /// Retire a validated settlement which could not install its terminal.
    ///
    /// # Errors
    ///
    /// Returns a contained panic payload if a retained source panics on drop.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// Invoke the host-only portion of one selected lexical port call exactly once.
///
/// Calls whose visible mutation must be paired with a prepared process route
/// are returned as [`ResidentPortSettlementPlan::Effect`]. The scheduler owns
/// that commit frame. Synchronous table reads and write admission complete
/// here and return only host-valued terminal recipes. The runtime handle is
/// required for host-backed open; synchronous table operations accept `None`.
#[doc(hidden)]
pub fn invoke_resident_port_call(
    call: ResidentPortCall,
    table: &mut crate::PortTable,
    handle: Option<&tokio::runtime::Handle>,
) -> Result<ResidentPortSettlementPlan, ResidentPortCallError> {
    let identity_error = |error| match error {
        crate::PortIdentityError::Storage => ResidentPortCallError::SystemLimit,
        crate::PortIdentityError::NonLocalPid
        | crate::PortIdentityError::NonLocalPort
        | crate::PortIdentityError::NonLocalRef => ResidentPortCallError::Badarg,
    };
    match call {
        ResidentPortCall::Ports => table
            .selected_ports_plan()
            .map(ResidentPortSettlementPlan::Build)
            .map_err(identity_error),
        ResidentPortCall::Open { owner, target } => {
            let handle = handle.ok_or(ResidentPortCallError::SystemLimit)?;
            crate::open_port_selected(target, owner, table, handle)
                .map(ResidentPortSettlementPlan::Port)
                .map_err(|error| match error {
                    ResidentPortOpenError::Badopt
                    | ResidentPortOpenError::Badarg
                    | ResidentPortOpenError::Errno(_)
                    | ResidentPortOpenError::Einval => ResidentPortCallError::Badarg,
                    ResidentPortOpenError::SystemLimit => ResidentPortCallError::SystemLimit,
                })
        }
        ResidentPortCall::Command {
            port,
            data,
            policy,
            return_role,
        } => {
            match crate::port_command_owned_policy(&port, data, policy, table).map_err(|error| {
                match error {
                    ResidentPortCommandError::Badarg => ResidentPortCallError::Badarg,
                    ResidentPortCommandError::Notsup => ResidentPortCallError::Notsup,
                    ResidentPortCommandError::SystemLimit => ResidentPortCallError::SystemLimit,
                }
            })? {
                ResidentPortCommandAdmission::Busy => Ok(ResidentPortSettlementPlan::Bool(false)),
                ResidentPortCommandAdmission::Write(write) => {
                    Ok(ResidentPortSettlementPlan::Write {
                        outcome: write.outcome,
                        suspended: write.suspended,
                        return_role,
                    })
                }
            }
        }
        ResidentPortCall::Info {
            port,
            item,
            registered_name,
        } => table
            .selected_port_info_plan(&port, item, registered_name)
            .map(ResidentPortSettlementPlan::Build)
            .map_err(identity_error),
        ResidentPortCall::GetData { port } => table
            .selected_port_data_plan(&port)
            .map_err(identity_error)?
            .map(ResidentPortSettlementPlan::Build)
            .ok_or(ResidentPortCallError::Badarg),
        ResidentPortCall::Close { port } => Ok(ResidentPortSettlementPlan::Effect(
            ResidentPortEffectPlan::Close { port },
        )),
        ResidentPortCall::Connect { port, new_owner } => Ok(ResidentPortSettlementPlan::Effect(
            ResidentPortEffectPlan::Connect { port, new_owner },
        )),
        ResidentPortCall::SetData { port, source } => Ok(ResidentPortSettlementPlan::Effect(
            ResidentPortEffectPlan::SetData { port, source },
        )),
        ResidentPortCall::Monitor {
            port,
            registered_name,
        } => Ok(ResidentPortSettlementPlan::Effect(
            ResidentPortEffectPlan::Monitor {
                port,
                registered_name,
            },
        )),
        ResidentPortCall::Demonitor { reference, options } => {
            Ok(ResidentPortSettlementPlan::Effect(
                ResidentPortEffectPlan::Demonitor { reference, options },
            ))
        }
        ResidentPortCall::Link { port } => Ok(ResidentPortSettlementPlan::Effect(
            ResidentPortEffectPlan::Link { port },
        )),
        ResidentPortCall::Unlink { port } => Ok(ResidentPortSettlementPlan::Effect(
            ResidentPortEffectPlan::Unlink { port },
        )),
        ResidentPortCall::Exit { port, reason } => Ok(ResidentPortSettlementPlan::Effect(
            ResidentPortEffectPlan::Exit { port, reason },
        )),
    }
}
