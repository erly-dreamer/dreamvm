//! Non-blocking reads and writes, send, sendv, sendto, sendmsg, recv and cancel.

use super::*;

// ---------------------------------------------------------------------------
// prim_socket:bind/2
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// prim_socket:listen/2
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// prim_socket:accept/2  (select protocol)
// ---------------------------------------------------------------------------

/// What a descriptor answers when asked what it is.
#[derive(Clone, Copy)]
pub(super) struct SockIdentity {
    pub(super) domain: SockDomain,
    pub(super) typ: SockType,
    pub(super) protocol: i32,
}

impl SockIdentity {
    pub(super) fn of(slot: &Slot) -> Self {
        Self {
            domain: slot.domain,
            typ: slot.typ,
            protocol: slot.protocol,
        }
    }
}

/// Result of a single non-blocking `accept(2)` attempt.
pub(super) enum AcceptNow {
    /// A connection was dequeued.
    Ready(ModernStream),
    /// The listen socket had no queued connection (would block).
    WouldBlock,
    /// A real accept error.
    Error(io::Error),
}

/// Attempt one non-blocking accept on a reactor-registered `TcpListener`.
///
/// A single `poll_accept` with a no-op waker is the non-blocking equivalent of
/// OTP's `accept(2)` attempt. DREAM arms the actual readiness wait separately,
/// on a duplicated descriptor, so discarding this waker is safe.
pub(super) fn try_accept_now(listener: &ModernListener) -> AcceptNow {
    let mut context = Context::from_waker(Waker::noop());
    match listener.poll_accept(&mut context) {
        Poll::Ready(Ok(stream)) => AcceptNow::Ready(stream),
        Poll::Ready(Err(error)) => AcceptNow::Error(error),
        Poll::Pending => AcceptNow::WouldBlock,
    }
}

// ---------------------------------------------------------------------------
// prim_socket:connect/3  (select protocol) and connect/1 (finalize)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// prim_socket:send/4  (select protocol)
// ---------------------------------------------------------------------------

pub(super) enum WriteNow {
    Complete(usize),
    Partial(usize),
    WouldBlock,
    Error(io::Error),
}

pub(super) fn try_write_now(
    wr: &Arc<Mutex<Option<ModernWriteHalf>>>,
    data: &[u8],
    flags: i32,
) -> WriteNow {
    use std::os::fd::AsRawFd;

    let write = wr.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(write) = write.as_ref() else {
        return WriteNow::Error(io::ErrorKind::NotConnected.into());
    };
    try_write_fd(write.as_fd().as_raw_fd(), data, flags)
}

pub(super) fn selected_try_write_now(wr: &SelectedWriter, data: &[u8], flags: i32) -> WriteNow {
    use std::os::fd::AsRawFd;

    match wr {
        SelectedWriter::Owned(wr) => try_write_now(wr, data, flags),
        SelectedWriter::Datagram(socket) => try_write_fd(socket.as_fd().as_raw_fd(), data, flags),
        SelectedWriter::Nonowning(descriptor) => try_write_fd(descriptor.0, data, flags),
    }
}

pub(super) fn try_write_fd(fd: i32, data: &[u8], flags: i32) -> WriteNow {
    match nix::sys::socket::send(
        fd,
        data,
        nix::sys::socket::MsgFlags::from_bits_retain(flags),
    )
    .map_err(nix_io_error)
    {
        Ok(written) if written == data.len() => WriteNow::Complete(written),
        Ok(written) => WriteNow::Partial(written),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            WriteNow::WouldBlock
        }
        Err(error) => WriteNow::Error(error),
    }
}

// ---------------------------------------------------------------------------
// prim_socket:recv/4  (select protocol)
// ---------------------------------------------------------------------------

/// Result of a single non-blocking stream read attempt.
pub(super) enum ReadNow {
    /// The requested data (all of `Length`, or whatever was available for
    /// `Length == 0`).
    Data(Vec<u8>),
    /// Orderly peer shutdown: `recv(2)` returned 0. OTP maps a stream EOF to
    /// `{error, closed}` (`recv_check_result` in `unix_socket_syncio.c`). The
    /// vector carries any bytes read before the FIN on a `Length > 0` receive,
    /// for OTP's `{error, {closed, Data}}` partial-data shape.
    Eof(Vec<u8>),
    /// A read error: `recv(2)` returned -1 with a mapped errno atom (e.g.
    /// `econnreset`, `etimedout`). The vector carries any partial bytes read
    /// before the error, for OTP's `{error, {Reason, Data}}` shape
    /// (`recv_check_fail` / `socket.erl` `recv_error/2`).
    Error(&'static str, Vec<u8>),
    /// Would block; carries any partial bytes already read (only non-empty for
    /// a `Length > 0` short read).
    WouldBlock(Vec<u8>),
}

/// Reserve all memory the stream receive can fill before admitting a reader
/// or consuming socket bytes. The syscall scratch is bounded independently of
/// the requested result size; the latter is retained as a fallible capacity
/// reservation so the read loop performs no further allocation.
pub(super) struct PreparedStreamRead {
    output: Vec<u8>,
    scratch: Vec<u8>,
}

pub(super) const STREAM_RECV_SYSCALL_BYTES: usize = 64 * 1024;

pub(super) fn prepare_stream_read(
    want: usize,
    zero_plan: (u32, usize),
) -> Result<PreparedStreamRead, ()> {
    let output_limit = if want == 0 {
        (zero_plan.0 as usize).checked_mul(zero_plan.1).ok_or(())?
    } else {
        want
    };
    if output_limit > isize::MAX as usize {
        return Err(());
    }
    let mut output = Vec::new();
    output.try_reserve_exact(output_limit).map_err(|_| ())?;
    let scratch_len = if want == 0 { zero_plan.1 } else { want }.min(STREAM_RECV_SYSCALL_BYTES);
    let mut scratch = Vec::new();
    scratch.try_reserve_exact(scratch_len).map_err(|_| ())?;
    scratch.resize(scratch_len, 0);
    Ok(PreparedStreamRead { output, scratch })
}

/// Message sockets consume one message per recv, even for an empty payload or
/// a short buffer. OTP's stream rNum loop does not apply to this boundary.
pub(super) fn prepare_message_read(
    want: usize,
    default_size: usize,
) -> Result<PreparedStreamRead, ()> {
    let size = if want == 0 { default_size } else { want };
    if size > isize::MAX as usize {
        return Err(());
    }
    let mut output = Vec::new();
    output.try_reserve_exact(size).map_err(|_| ())?;
    output.resize(size, 0);
    Ok(PreparedStreamRead {
        output,
        scratch: Vec::new(),
    })
}

pub(super) fn try_message_read(fd: i32, flags: i32, mut buffers: PreparedStreamRead) -> ReadNow {
    let attempt = nix::sys::socket::recv(
        fd,
        &mut buffers.output,
        nix::sys::socket::MsgFlags::from_bits_retain(flags),
    )
    .map_err(nix_io_error);
    match attempt {
        Ok(count) => {
            // MSG_TRUNC may report the original message length. Only the
            // initialized destination bytes belong to the returned binary.
            buffers.output.truncate(count.min(buffers.output.len()));
            ReadNow::Data(buffers.output)
        }
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => ReadNow::WouldBlock(Vec::new()),
        Err(error) => ReadNow::Error(io_reason(&error), Vec::new()),
    }
}

/// Attempt one non-blocking read on the stream's read half.
///
/// `Length == 0` returns whatever is available, sized by the descriptor's
/// `{otp, rcvbuf}` plan: up to `reads` buffers of `size` bytes, stopping as
/// soon as one comes back short. That is OTP's `recv_check_full_maybe_done`
/// loop, which is why `{4, 4}` on a stream yields sixteen bytes and a bare `4`
/// yields four. `Length > 0` loops instead until `want` bytes are collected or
/// the socket would block. A failed `try_lock` (a concurrent reader, e.g. an
/// in-flight readiness wait) is treated as would-block.
///
/// Reads issue a raw recv(2) on the stream's fd instead of tokio's
/// `try_read`: `try_read` consults tokio's cached readiness and can report
/// `WouldBlock` without issuing the syscall while data (or the EOF from a
/// peer `shutdown`) is already queued in the kernel — observed as a spurious
/// `{error,timeout}` where OTP reports `{error,closed}` in the shutdown
/// differential. The descriptor is non-blocking, so an empty buffer still
/// returns `WouldBlock` immediately.
pub(super) fn try_read_now(
    rd: &Arc<tokio::sync::Mutex<ModernReadHalf>>,
    want: usize,
    zero_plan: (u32, usize),
    flags: i32,
    buffers: PreparedStreamRead,
) -> ReadNow {
    use std::os::fd::AsRawFd;

    let Ok(g) = rd.try_lock() else {
        return ReadNow::WouldBlock(Vec::new());
    };
    try_read_fd(g.as_fd().as_raw_fd(), want, zero_plan, flags, buffers)
}

pub(super) fn try_read_fd(
    fd: i32,
    want: usize,
    zero_plan: (u32, usize),
    flags: i32,
    mut buffers: PreparedStreamRead,
) -> ReadNow {
    let msg_flags = nix::sys::socket::MsgFlags::from_bits_retain(flags);
    if want == 0 {
        let (reads, size) = zero_plan;
        'reads: for _ in 0..reads {
            let mut remaining = size;
            loop {
                let take = remaining.min(buffers.scratch.len());
                match nix::sys::socket::recv(fd, &mut buffers.scratch[..take], msg_flags)
                    .map_err(nix_io_error)
                {
                    Ok(0) => return ReadNow::Eof(buffers.output),
                    Ok(n) => {
                        buffers.output.extend_from_slice(&buffers.scratch[..n]);
                        remaining -= n;
                        // A short read ends this zero-length receive just as
                        // a short OTP `rbufsz` read does.
                        if n < take {
                            break 'reads;
                        }
                        if remaining == 0 {
                            break;
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if buffers.output.is_empty() {
                            return ReadNow::WouldBlock(buffers.output);
                        }
                        break 'reads;
                    }
                    Err(ref e) => return ReadNow::Error(io_reason(e), buffers.output),
                }
            }
        }
        return ReadNow::Data(buffers.output);
    }
    loop {
        let remaining = want - buffers.output.len();
        let take = remaining.min(buffers.scratch.len());
        match nix::sys::socket::recv(fd, &mut buffers.scratch[..take], msg_flags)
            .map_err(nix_io_error)
        {
            Ok(0) => return ReadNow::Eof(buffers.output),
            Ok(n) => {
                buffers.output.extend_from_slice(&buffers.scratch[..n]);
                if buffers.output.len() >= want {
                    return ReadNow::Data(buffers.output);
                }
            }
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                return ReadNow::WouldBlock(buffers.output);
            }
            Err(ref e) => return ReadNow::Error(io_reason(e), buffers.output),
        }
    }
}

pub(super) fn selected_socket_binary_arg(
    args: BifArgs<'_>,
    ordinal: usize,
) -> Result<Vec<u8>, ExceptionSpec> {
    match args.with_term_ref(ordinal, |value| value.as_binary_bytes()) {
        Ok(Ok(Some(bytes))) => Ok(bytes),
        Ok(Ok(None)) => Err(ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(ExceptionSpec::SystemLimit)
        }
        Ok(Err(_)) | Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

pub(super) fn selected_socket_select_ref_key(
    handle: &dreamvm_term::Ref,
    registry: &PrimSocketRegistry,
) -> Result<RefKey, ExceptionSpec> {
    let words = handle.ids();
    if handle.local_parts(&registry.identity_domain).is_none() || words.len() < 3 {
        return Err(ExceptionSpec::Badarg);
    }
    Ok([words[0], words[1], words[2]])
}

pub(super) fn selected_send_partial<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    written: usize,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let select = builder.atom(Atom::known("select"))?;
        let written = match i64::try_from(written) {
            Ok(written) => builder.signed_integer(written)?,
            Err(_) => builder.bigint(num_bigint::BigInt::from(written))?,
        };
        let result = builder.tuple(&[select, written])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

pub(super) struct SelectedSendVector {
    pub(super) chunks: Vec<Vec<u8>>,
    pub(super) byte_len: usize,
    pub(super) has_tail: bool,
}

pub(super) enum SelectedSendVectorRejection {
    Invalid,
    Exception(ExceptionSpec),
}

/// OTP's `enif_inspect_iovec` examines at most `iov_max` list elements per
/// NIF invocation. `prim_socket:sendv_result/5` retries the remaining list
/// immediately when the inspected prefix was written in full.
pub(super) fn selected_send_vector_arg(
    args: BifArgs<'_>,
) -> Result<SelectedSendVector, SelectedSendVectorRejection> {
    let limit = usize::try_from(host_iov_max().max(16)).unwrap_or(16);
    let projected = args.with_term_ref(1, |value| {
        let mut chunks = Vec::new();
        let mut byte_len = 0usize;
        let mut invalid = false;
        let mut projection_failure = None;
        let visited = value.visit_list(limit, |item| {
            let TermRefListItem::Element(item) = item else {
                invalid = true;
                return false;
            };
            let bytes = match item.as_binary_bytes() {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    invalid = true;
                    return false;
                }
                Err(RegionSetTermProjectionRejection::Allocation) => {
                    projection_failure = Some(ExceptionSpec::SystemLimit);
                    return false;
                }
                Err(_) => {
                    projection_failure = Some(ExceptionSpec::RustPanic);
                    return false;
                }
            };
            let Some(sum) = byte_len.checked_add(bytes.len()) else {
                invalid = true;
                return false;
            };
            if sum > isize::MAX as usize {
                invalid = true;
                return false;
            }
            byte_len = sum;
            if !bytes.is_empty() {
                if chunks.try_reserve(1).is_err() {
                    projection_failure = Some(ExceptionSpec::SystemLimit);
                    return false;
                }
                chunks.push(bytes);
            }
            true
        });
        if let Some(exception) = projection_failure {
            return Err(SelectedSendVectorRejection::Exception(exception));
        }
        if invalid {
            return Err(SelectedSendVectorRejection::Invalid);
        }
        match visited {
            Ok(RegionSetListVisit::Proper { .. }) => Ok(SelectedSendVector {
                chunks,
                byte_len,
                has_tail: false,
            }),
            Ok(RegionSetListVisit::Limit { .. }) => Ok(SelectedSendVector {
                chunks,
                byte_len,
                has_tail: true,
            }),
            Ok(RegionSetListVisit::Improper { .. } | RegionSetListVisit::Cycle { .. }) => {
                Err(SelectedSendVectorRejection::Invalid)
            }
            Ok(RegionSetListVisit::Stopped { .. }) => Err(SelectedSendVectorRejection::Exception(
                ExceptionSpec::RustPanic,
            )),
            Err(RegionSetTermProjectionRejection::Allocation) => Err(
                SelectedSendVectorRejection::Exception(ExceptionSpec::SystemLimit),
            ),
            Err(_) => Err(SelectedSendVectorRejection::Exception(
                ExceptionSpec::RustPanic,
            )),
        }
    });
    match projected {
        Ok(result) => result,
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            Err(SelectedSendVectorRejection::Exception(
                ExceptionSpec::SystemLimit,
            ))
        }
        Err(_) => Err(SelectedSendVectorRejection::Exception(
            ExceptionSpec::RustPanic,
        )),
    }
}

pub(super) fn try_writev_now(
    wr: &SelectedWriter,
    vector: &SelectedSendVector,
) -> Result<WriteNow, ExceptionSpec> {
    let mut slices = Vec::new();
    slices
        .try_reserve_exact(vector.chunks.len())
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    slices.extend(vector.chunks.iter().map(|chunk| io::IoSlice::new(chunk)));
    let attempt = match wr {
        SelectedWriter::Owned(wr) => {
            let write = wr.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(write) = write.as_ref() else {
                return Ok(WriteNow::Error(io::ErrorKind::NotConnected.into()));
            };
            nix::sys::uio::writev(write.as_fd(), &slices).map_err(nix_io_error)
        }
        SelectedWriter::Datagram(socket) => {
            nix::sys::uio::writev(socket.as_fd(), &slices).map_err(nix_io_error)
        }
        SelectedWriter::Nonowning(descriptor) => descriptor.writev(&slices),
    };
    Ok(match attempt {
        Ok(written) if written == vector.byte_len => WriteNow::Complete(written),
        Ok(written) => WriteNow::Partial(written),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            WriteNow::WouldBlock
        }
        Err(error) => WriteNow::Error(error),
    })
}

pub(super) fn selected_sendv_count<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    tag: &'static str,
    written: usize,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let tag = builder.atom(Atom::known(tag))?;
        let written = match i64::try_from(written) {
            Ok(written) => builder.signed_integer(written)?,
            Err(_) => builder.bigint(num_bigint::BigInt::from(written))?,
        };
        let result = builder.tuple(&[tag, written])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

/// The private vector leaf reports only the inspected-prefix byte count.
/// `prim_socket:sendv_result/5` owns the remaining IOV and its immediate
/// `iov` retry, while this leaf owns descriptor FIFO and select registration.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_sendv",
    arity = 3,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_sendv_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let handle = match selected_select_handle_arg(args, 2) {
        Ok(Some(handle)) => handle,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let handle_key = match selected_socket_select_ref_key(&handle, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let wr = {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Stream(stream) => SelectedWriter::Owned(Arc::clone(&stream.wr)),
            SockState::Udp(socket) => SelectedWriter::Datagram(Arc::clone(socket)),
            SockState::Nonowning {
                descriptor,
                connecting: true,
                ..
            } => {
                let _ = descriptor;
                return selected_open_result(call, args, "invalid", "state");
            }
            SockState::Nonowning { descriptor, .. } => SelectedWriter::Nonowning(*descriptor),
            SockState::Closed => return selected_open_result(call, args, "error", "closed"),
            SockState::Connecting(_) => {
                return selected_open_result(call, args, "invalid", "state");
            }
            _ => return selected_open_result(call, args, "error", "enotconn"),
        }
    };
    let vector = match selected_send_vector_arg(args) {
        Ok(vector) => vector,
        Err(SelectedSendVectorRejection::Invalid) => {
            return selected_open_result(call, args, "invalid", "iov");
        }
        Err(SelectedSendVectorRejection::Exception(exception)) => {
            return selected_socket_raise(call, exception);
        }
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let Some(owner) = async_bif::owning_pid_attribution() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    if owner.local_parts(&registry.identity_domain).is_none() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let registration = match admit_writer_ref(&slot, handle_key, handle, owner.clone()) {
        QueueAdmission::Waiting(registration) => {
            let outcome = call
                .return_atom(args, Atom::known("select"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                });
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                slot.write_selected.store(true, Ordering::Release);
                arm_queued_send_ready_ref(slot.registry.socket_ref.clone(), registration, wr);
            } else if let Some(registration) = take_owned_queued_select(
                &slot.write_queue,
                &slot.pending_send,
                &handle_key,
                Some(&owner),
            ) {
                cancel_select_registration(&registration);
            }
            return outcome;
        }
        QueueAdmission::SystemLimit => {
            return selected_open_result(call, args, "error", "system_limit");
        }
        QueueAdmission::Active(registration) => registration,
    };
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .write_tries += 1;
    let attempt = match try_writev_now(&wr, &vector) {
        Ok(attempt) => attempt,
        Err(exception) => {
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            return selected_socket_raise(call, exception);
        }
    };
    match attempt {
        WriteNow::Complete(written) if !vector.has_tail => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_success(written);
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            call.return_atom(args, Atom::known("ok"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                })
        }
        WriteNow::Complete(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_byte += written as u64;
            let outcome = selected_sendv_count(call, args, "iov", written);
            if !matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            }
            outcome
        }
        WriteNow::Partial(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_byte += written as u64;
            let outcome = selected_sendv_count(call, args, "select", written);
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                slot.write_selected.store(true, Ordering::Release);
                arm_queued_send_ready_ref(slot.registry.socket_ref.clone(), registration, wr);
            } else {
                complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            }
            outcome
        }
        WriteNow::WouldBlock => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_waits += 1;
            let outcome = call
                .return_atom(args, Atom::known("select"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                });
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                slot.write_selected.store(true, Ordering::Release);
                arm_queued_send_ready_ref(slot.registry.socket_ref.clone(), registration, wr);
            } else {
                complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            }
            outcome
        }
        WriteNow::Error(error) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_fails += 1;
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            selected_open_result(call, args, "error", io_reason(&error))
        }
    }
}

/// OTP's private send leaf takes an already encoded flags integer and a
/// whole-byte binary. A blocked writer keeps its reference in the socket's
/// FIFO; the wrapper owns the unsent binary and retries after select.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_send",
    arity = 4,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_send_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let handle = match selected_select_handle_arg(args, 3) {
        Ok(Some(handle)) => handle,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let handle_key = match selected_socket_select_ref_key(&handle, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let data = match selected_socket_binary_arg(args, 1) {
        Ok(data) => data,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let flags = match selected_socket_option_number(args, 2) {
        Ok(Some(flags)) => flags,
        Ok(None) => return selected_socket_integer_range(call, args, 2),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let wr = {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Stream(stream) => SelectedWriter::Owned(Arc::clone(&stream.wr)),
            SockState::Udp(socket) => SelectedWriter::Datagram(Arc::clone(socket)),
            SockState::Nonowning {
                descriptor,
                connecting: true,
                ..
            } => {
                let _ = descriptor;
                return selected_open_result(call, args, "invalid", "state");
            }
            SockState::Nonowning { descriptor, .. } => SelectedWriter::Nonowning(*descriptor),
            SockState::Closed => return selected_open_result(call, args, "error", "closed"),
            SockState::Connecting(_) => {
                return selected_open_result(call, args, "invalid", "state");
            }
            _ => return selected_open_result(call, args, "error", "enotconn"),
        }
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let Some(owner) = async_bif::owning_pid_attribution() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    if owner.local_parts(&registry.identity_domain).is_none() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let registration = match admit_writer_ref(&slot, handle_key, handle, owner.clone()) {
        QueueAdmission::Waiting(registration) => {
            let outcome = match call.return_atom(args, Atom::known("select")) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    if let Some(registration) = take_owned_queued_select(
                        &slot.write_queue,
                        &slot.pending_send,
                        &handle_key,
                        Some(&owner),
                    ) {
                        cancel_select_registration(&registration);
                    }
                    return selected_socket_raise(call, selected_socket_install_failure(failure));
                }
            };
            slot.write_selected.store(true, Ordering::Release);
            arm_queued_send_ready_ref(slot.registry.socket_ref.clone(), registration, wr);
            return outcome;
        }
        QueueAdmission::SystemLimit => {
            return selected_open_result(call, args, "error", "system_limit");
        }
        QueueAdmission::Active(registration) => registration,
    };
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .write_tries += 1;
    let attempt = selected_try_write_now(&wr, &data, flags);
    match attempt {
        WriteNow::Complete(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_success(written);
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            call.return_atom(args, Atom::known("ok"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                })
        }
        WriteNow::Partial(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_byte += written as u64;
            let outcome = selected_send_partial(call, args, written);
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                slot.write_selected.store(true, Ordering::Release);
                arm_queued_send_ready_ref(slot.registry.socket_ref.clone(), registration, wr);
            } else {
                complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            }
            outcome
        }
        WriteNow::WouldBlock => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_waits += 1;
            let outcome = call
                .return_atom(args, Atom::known("select"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                });
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                slot.write_selected.store(true, Ordering::Release);
                arm_queued_send_ready_ref(slot.registry.socket_ref.clone(), registration, wr);
            } else {
                complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            }
            outcome
        }
        WriteNow::Error(error) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_fails += 1;
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            selected_open_result(call, args, "error", io_reason(&error))
        }
    }
}

pub(super) fn selected_sendto_address_arg(
    args: BifArgs<'_>,
) -> Result<Option<socket2::SockAddr>, ExceptionSpec> {
    match args.with_term_ref(2, |value| {
        let projection = value.bounded_map_pairs(usize::MAX, 8)
            .map_err(selected_option_projection_failure)?;
        let pairs = match projection {
            RegionSetBoundedMapProjection::Pairs(pairs) => pairs,
            RegionSetBoundedMapProjection::NotMap => return Ok(None),
            RegionSetBoundedMapProjection::Limit { .. } => return Err(ExceptionSpec::SystemLimit),
        };
        let family = selected_ioctl_map_value(&pairs, "family");
        let native = match family {
            Some(LexicalBoundedMapField::Small(family)) => match i32::try_from(*family) {
                Ok(family) => Some(family),
                Err(_) => return Ok(None),
            },
            Some(LexicalBoundedMapField::Atom(family)) if family.as_str() == "unspec" => Some(libc::AF_UNSPEC),
            _ => None,
        };
        if let Some(family) = native {
            let Some(bytes) = value.atom_map_iodata(&Atom::known("addr"))
                .map_err(selected_option_projection_failure)? else { return Ok(None); };
            return Ok(crate::raw_sockopt::sendto_native_address(family, &bytes));
        }
        if matches!(family, Some(LexicalBoundedMapField::Atom(family)) if family.as_str() == "local") {
            let Some(path) = value.atom_map_iodata(&Atom::known("path"))
                .map_err(selected_option_projection_failure)? else { return Ok(None); };
            return Ok(crate::raw_sockopt::sendto_local_address(&path));
        }
        match selected_endpoint_pairs(&pairs)? {
            Some(SocketEndpoint::Inet(address)) => Ok(Some(address.into())),
            Some(SocketEndpoint::Local(_)) | None => Ok(None),
        }
    }) {
        Ok(result) => result,
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => Err(ExceptionSpec::SystemLimit),
        Err(_) => Err(ExceptionSpec::RustPanic),
    }
}

pub(super) fn selected_sendto_invalid_error<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reason: &'static str,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], |builder| {
        let error = builder.atom(Atom::known("error"))?;
        let invalid = builder.atom(Atom::known("invalid"))?;
        let reason = builder.atom(Atom::known(reason))?;
        let detail = builder.tuple(&[invalid, reason])?;
        let result = builder.tuple(&[error, detail])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

/// Keep the descriptor owner locked across the one synchronous syscall.
/// The readiness task never receives this payload or performs a retry.
pub(super) fn selected_try_sendto_now(
    slot: &Slot,
    data: &[u8],
    flags: i32,
    address: &socket2::SockAddr,
) -> Result<WriteNow, &'static str> {
    use std::os::fd::AsRawFd;
    let state = slot.state.lock().expect("socket slot poisoned");
    let fd = match &*state {
        SockState::Closed => return Err("closed"),
        SockState::Connecting(_)
        | SockState::Nonowning {
            connecting: true, ..
        } => return Err("state"),
        SockState::Raw(socket) => socket.as_raw_fd(),
        SockState::Udp(socket) => socket.as_fd().as_raw_fd(),
        SockState::Listener(listener) => listener.as_fd().as_raw_fd(),
        SockState::Nonowning { descriptor, .. } => descriptor.0,
        SockState::Stream(stream) => {
            let write = stream
                .wr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(write) = write.as_ref() else {
                return Err("closed");
            };
            return Ok(selected_sendto_attempt(
                crate::raw_sockopt::sendto_ordinal(write.as_fd().as_raw_fd(), data, flags, address),
                data.len(),
            ));
        }
    };
    Ok(selected_sendto_attempt(
        crate::raw_sockopt::sendto_ordinal(fd, data, flags, address),
        data.len(),
    ))
}

pub(super) fn selected_sendto_attempt(result: io::Result<usize>, length: usize) -> WriteNow {
    match result {
        Ok(written) if written == length => WriteNow::Complete(written),
        Ok(written) => WriteNow::Partial(written),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
            ) =>
        {
            WriteNow::WouldBlock
        }
        Err(error) => WriteNow::Error(error),
    }
}

pub(super) fn arm_queued_sendto_ready_ref(slot: &Slot, registration: Arc<SelectRegistration>) {
    let socket_ref = slot.registry.socket_ref.clone();
    let descriptor = {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Nonowning { descriptor, .. } => {
                arm_ordinal_ready(socket_ref, registration, *descriptor, true, None);
                return;
            }
            SockState::Raw(socket) => socket.as_fd().try_clone_to_owned(),
            SockState::Udp(socket) => socket.as_fd().try_clone_to_owned(),
            SockState::Listener(listener) => listener.as_fd().try_clone_to_owned(),
            SockState::Connecting(stream) => stream.as_fd().try_clone_to_owned(),
            SockState::Stream(stream) => {
                let write = stream
                    .wr
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match write.as_ref() {
                    Some(write) => write.as_fd().try_clone_to_owned(),
                    None => {
                        queue_select_notification(&registration, socket_ref, select_closed());
                        return;
                    }
                }
            }
            SockState::Closed => {
                queue_select_notification(&registration, socket_ref, select_closed());
                return;
            }
        }
    };
    let descriptor = match descriptor {
        Ok(descriptor) => descriptor,
        Err(error) => {
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let readiness = match tokio::io::unix::AsyncFd::new(descriptor) {
        Ok(readiness) => readiness,
        Err(error) => {
            queue_select_notification(&registration, socket_ref, select_abort_reason(&error));
            return;
        }
    };
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let registration_task = Arc::clone(&registration);
    let task = runtime.spawn(async move {
        let notification = match readiness.writable().await {
            Ok(_guard) => SelectNotification::Select,
            Err(error) => select_abort_reason(&error),
        };
        queue_select_notification(&registration_task, socket_ref, notification);
    });
    install_select_abort(&registration, task.abort_handle());
}

/// OTP aborts queued writers after a hard send error instead of promoting one.
pub(super) fn selected_abort_sendto_queue(slot: &Slot, reason: &'static str) {
    let (current, waiting, mut pending) = {
        let mut queue = slot.write_queue.lock().expect("write queue poisoned");
        let mut pending = slot.pending_send.lock().expect("pending send poisoned");
        (
            queue.current.take(),
            std::mem::take(&mut queue.waiting),
            std::mem::take(&mut *pending),
        )
    };
    let reason = Atom::from_utf8(reason.as_bytes()).expect("host errno name is a valid atom");
    if let Some(registration) = current.and_then(|key| pending.remove(&key)) {
        cancel_select_registration(&registration);
    }
    for key in waiting {
        if let Some(registration) = pending.remove(&key) {
            cancel_select_registration(&registration);
            publish_select_notification(
                &registration,
                slot.registry.socket_ref.clone(),
                SelectNotification::Abort(reason.clone()),
            );
        }
    }
    for (_, registration) in pending {
        cancel_select_registration(&registration);
    }
}

/// Send to the wrapper's encoded destination using the socket's write FIFO.
/// The caller retains its binary and address across a select notification;
/// readiness never sends payload on the caller's behalf.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_sendto",
    arity = 5,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_sendto_5_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let slot = registry.get(&key);
    if slot.is_none() && registry.closed_info(&key).is_none() {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let handle = match selected_select_handle_arg(args, 4) {
        Ok(Some(handle)) => handle,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let handle_key = match selected_socket_select_ref_key(&handle, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let data = match args.with_term_ref(1, selected_native_binary) {
        Ok(Ok(Some(data))) => data,
        Ok(Ok(None)) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Ok(Err(exception)) => return selected_socket_raise(call, exception),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let flags = match selected_socket_option_number(args, 3) {
        Ok(Some(flags)) => flags,
        Ok(None) => return selected_socket_integer_range(call, args, 3),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let address = match selected_sendto_address_arg(args) {
        Ok(Some(address)) => address,
        Ok(None) => return selected_open_result(call, args, "invalid", "sockaddr"),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = slot else {
        return selected_open_result(call, args, "error", "closed");
    };
    {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Closed => return selected_open_result(call, args, "error", "closed"),
            SockState::Connecting(_)
            | SockState::Nonowning {
                connecting: true, ..
            } => {
                return selected_sendto_invalid_error(call, args, "state");
            }
            _ => {}
        }
    }
    if isize::try_from(data.len()).is_err() {
        return selected_sendto_invalid_error(call, args, "data_size");
    }
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let Some(owner) = async_bif::owning_pid_attribution() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    if owner.local_parts(&registry.identity_domain).is_none() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    {
        let queue = slot.write_queue.lock().expect("write queue poisoned");
        let pending = slot.pending_send.lock().expect("pending send poisoned");
        if queue.current.is_some_and(|current| {
            pending
                .get(&current)
                .is_some_and(|registration| registration.owner != owner)
        }) && queue.waiting.iter().any(|key| {
            pending
                .get(key)
                .is_some_and(|registration| registration.owner == owner)
        }) {
            return selected_socket_raise(call, ExceptionSpec::SocketInvalidState);
        }
    }
    let registration = match admit_writer_ref(&slot, handle_key, handle, owner.clone()) {
        QueueAdmission::Waiting(registration) => {
            let outcome = match call.return_atom(args, Atom::known("select")) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    if let Some(registration) = take_owned_queued_select(
                        &slot.write_queue,
                        &slot.pending_send,
                        &handle_key,
                        Some(&owner),
                    ) {
                        cancel_select_registration(&registration);
                    }
                    return selected_socket_raise(call, selected_socket_install_failure(failure));
                }
            };
            slot.write_selected.store(true, Ordering::Release);
            arm_queued_sendto_ready_ref(&slot, registration);
            return outcome;
        }
        QueueAdmission::SystemLimit => {
            return selected_open_result(call, args, "error", "system_limit");
        }
        QueueAdmission::Active(registration) => registration,
    };
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .write_tries += 1;
    let attempt = match selected_try_sendto_now(&slot, &data, flags, &address) {
        Ok(attempt) => attempt,
        Err(reason) => {
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            return if reason == "closed" {
                selected_open_result(call, args, "error", "closed")
            } else {
                selected_sendto_invalid_error(call, args, "state")
            };
        }
    };
    match attempt {
        WriteNow::Complete(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_success(written);
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            call.return_atom(args, Atom::known("ok"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                })
        }
        WriteNow::Partial(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_byte += written as u64;
            let outcome = selected_send_partial(call, args, written);
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                slot.write_selected.store(true, Ordering::Release);
                arm_queued_sendto_ready_ref(&slot, registration);
            } else {
                complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            }
            outcome
        }
        WriteNow::WouldBlock => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_waits += 1;
            let outcome = call
                .return_atom(args, Atom::known("select"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                });
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                slot.write_selected.store(true, Ordering::Release);
                arm_queued_sendto_ready_ref(&slot, registration);
            } else {
                complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            }
            outcome
        }
        WriteNow::Error(error) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_fails += 1;
            selected_abort_sendto_queue(&slot, io_reason(&error));
            selected_open_result(call, args, "error", io_reason(&error))
        }
    }
}

/// Send an inspected binary IOV prefix and encoded control messages.
/// The OTP wrapper retains the original message and unsent IOV across select;
/// readiness only notifies the caller and never owns or retries its payload.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_sendmsg",
    arity = 5,
    cost = 15,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_sendmsg_5_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let slot = registry.get(&key);
    if slot.is_none() && registry.closed_info(&key).is_none() {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let handle = match selected_select_handle_arg(args, 3) {
        Ok(Some(handle)) => handle,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let handle_key = match selected_socket_select_ref_key(&handle, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let is_map = match args.with_term_ref(1, |value| value.class()) {
        Ok(Ok(dreamvm_term::LexicalTermClass::Map { .. })) => true,
        Ok(Ok(_)) => false,
        Ok(Err(error)) => {
            return selected_socket_raise(call, selected_option_projection_failure(error));
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    if !is_map {
        return selected_socket_raise(call, ExceptionSpec::Badarg);
    }
    let flags = match selected_socket_option_number(args, 2) {
        Ok(Some(flags)) => flags,
        Ok(None) => return selected_socket_integer_range(call, args, 2),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = slot else {
        return selected_open_result(call, args, "error", "closed");
    };
    {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Closed => return selected_open_result(call, args, "error", "closed"),
            SockState::Connecting(_)
            | SockState::Nonowning {
                connecting: true, ..
            } => {
                return selected_sendto_invalid_error(call, args, "state");
            }
            _ => {}
        }
    }
    if tokio::runtime::Handle::try_current().is_err() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    let Some(owner) = async_bif::owning_pid_attribution() else {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    };
    if owner.local_parts(&registry.identity_domain).is_none() {
        return selected_socket_raise(call, ExceptionSpec::NoRuntime);
    }
    {
        let queue = slot.write_queue.lock().expect("write queue poisoned");
        let pending = slot.pending_send.lock().expect("pending send poisoned");
        if queue.current.is_some_and(|current| {
            pending
                .get(&current)
                .is_some_and(|registration| registration.owner != owner)
        }) && queue.waiting.iter().any(|key| {
            pending
                .get(key)
                .is_some_and(|registration| registration.owner == owner)
        }) {
            return selected_socket_raise(call, ExceptionSpec::SocketInvalidState);
        }
    }
    let already_current = slot
        .write_queue
        .lock()
        .expect("write queue poisoned")
        .current
        .is_some();
    let registration = match admit_writer_ref(&slot, handle_key, handle, owner.clone()) {
        QueueAdmission::Waiting(registration) => {
            let outcome = match call.return_atom(args, Atom::known("select")) {
                Ok(outcome) => outcome,
                Err(failure) => {
                    if let Some(registration) = take_owned_queued_select(
                        &slot.write_queue,
                        &slot.pending_send,
                        &handle_key,
                        Some(&owner),
                    ) {
                        cancel_select_registration(&registration);
                    }
                    return selected_socket_raise(call, selected_socket_install_failure(failure));
                }
            };
            slot.write_selected.store(true, Ordering::Release);
            arm_queued_sendto_ready_ref(&slot, registration);
            return outcome;
        }
        QueueAdmission::SystemLimit => {
            return selected_open_result(call, args, "error", "system_limit");
        }
        QueueAdmission::Active(registration) => registration,
    };
    // OTP checks competing writers before projecting the payload. A newly
    // admitted position is removed if projection rejects before any syscall;
    // an existing current writer retains its position, as send_check_writer does.
    let mut admission = SelectedSendmsgAdmission {
        slot: &slot,
        owner: &owner,
        release: !already_current,
    };
    let projected_address = match args.with_term_ref(1, |value| value.socket_message_address()) {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => {
            return selected_socket_raise(call, selected_option_projection_failure(error));
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let address = match projected_address {
        dreamvm_term::LexicalSocketField::Absent => None,
        dreamvm_term::LexicalSocketField::Invalid => {
            return selected_open_result(call, args, "invalid", "addr");
        }
        dreamvm_term::LexicalSocketField::Value(value) => match selected_sendmsg_address(value) {
            Ok(Some(value)) => Some(value),
            Ok(None) => return selected_open_result(call, args, "invalid", "addr"),
            Err(exception) => return selected_socket_raise(call, exception),
        },
    };
    let vector = match selected_sendmsg_vector(args) {
        Ok(vector) if !vector.has_tail || matches!(slot.typ, SockType::Stream) => vector,
        Ok(_) | Err(SelectedSendVectorRejection::Invalid) => {
            return selected_open_result(call, args, "invalid", "iov");
        }
        Err(SelectedSendVectorRejection::Exception(exception)) => {
            return selected_socket_raise(call, exception);
        }
    };
    let projected_controls = match args.with_term_ref(1, |value| value.socket_message_controls()) {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => {
            return selected_socket_raise(call, selected_option_projection_failure(error));
        }
        Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let controls = match projected_controls {
        dreamvm_term::LexicalSocketField::Absent => Vec::new(),
        dreamvm_term::LexicalSocketField::Invalid => {
            return selected_open_result(call, args, "invalid", "ctrl");
        }
        dreamvm_term::LexicalSocketField::Value(value) => {
            let capacity = slot.otp.lock().expect("socket options poisoned").wctrlsz;
            match selected_sendmsg_controls(value, capacity) {
                Ok(Some(value)) => value,
                Ok(None) => return selected_open_result(call, args, "invalid", "ctrl"),
                Err(exception) => return selected_socket_raise(call, exception),
            }
        }
    };
    admission.release = false;
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .write_tries += 1;
    let attempt = match selected_try_sendmsg_now(&slot, &vector, flags, address.as_ref(), &controls)
    {
        Ok(attempt) => attempt,
        Err(reason) => {
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            return if reason == "closed" {
                selected_open_result(call, args, "error", "closed")
            } else {
                selected_sendto_invalid_error(call, args, "state")
            };
        }
    };
    match attempt {
        WriteNow::Complete(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_success(written);
            complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            if vector.has_tail {
                call.return_built(args, &[], |builder| {
                    let iov = builder.atom(Atom::known("iov"))?;
                    let written = builder.signed_integer(
                        i64::try_from(written)
                            .map_err(|_| RegionSetTermBuildRejection::Allocation)?,
                    )?;
                    let result = builder.tuple(&[iov, written])?;
                    builder.select(result)
                })
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                })
            } else {
                call.return_atom(args, Atom::known("ok"))
                    .unwrap_or_else(|failure| {
                        selected_socket_raise(call, selected_socket_install_failure(failure))
                    })
            }
        }
        WriteNow::Partial(written) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_byte += written as u64;
            let outcome = selected_send_partial(call, args, written);
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                slot.write_selected.store(true, Ordering::Release);
                arm_queued_sendto_ready_ref(&slot, registration);
            } else {
                complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            }
            outcome
        }
        WriteNow::WouldBlock => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_waits += 1;
            let outcome = call
                .return_atom(args, Atom::known("select"))
                .unwrap_or_else(|failure| {
                    selected_socket_raise(call, selected_socket_install_failure(failure))
                });
            if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                slot.write_selected.store(true, Ordering::Release);
                arm_queued_sendto_ready_ref(&slot, registration);
            } else {
                complete_operation(&slot.write_queue, &slot.pending_send, Some(&owner));
            }
            outcome
        }
        WriteNow::Error(error) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .write_fails += 1;
            selected_abort_sendto_queue(&slot, io_reason(&error));
            selected_open_result(call, args, "error", io_reason(&error))
        }
    }
}

pub(super) struct SelectedSendmsgAdmission<'source> {
    slot: &'source Slot,
    owner: &'source Pid,
    release: bool,
}

impl Drop for SelectedSendmsgAdmission<'_> {
    fn drop(&mut self) {
        if self.release {
            complete_operation(
                &self.slot.write_queue,
                &self.slot.pending_send,
                Some(self.owner),
            );
        }
    }
}

pub(super) fn selected_sendmsg_address(
    address: dreamvm_term::LexicalSocketAddress,
) -> Result<Option<socket2::SockAddr>, ExceptionSpec> {
    let field = |name: &str| {
        address
            .fields
            .iter()
            .find_map(|(key, value)| (key.as_str() == name).then_some(value))
    };
    let native = match field("family") {
        Some(LexicalBoundedMapField::Small(family)) => match i32::try_from(*family) {
            Ok(family) => Some(family),
            Err(_) => return Ok(None),
        },
        Some(LexicalBoundedMapField::Atom(atom)) if atom.as_str() == "unspec" => {
            Some(libc::AF_UNSPEC)
        }
        _ => None,
    };
    if let Some(family) = native {
        return Ok(address
            .native_data
            .as_deref()
            .and_then(|bytes| crate::raw_sockopt::sendto_native_address(family, bytes)));
    }
    if matches!(field("family"), Some(LexicalBoundedMapField::Atom(atom)) if atom.as_str() == "local")
    {
        return Ok(address
            .local_path
            .as_deref()
            .and_then(crate::raw_sockopt::sendto_local_address));
    }
    let mut pairs = Vec::new();
    pairs
        .try_reserve_exact(address.fields.len())
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    for (key, value) in address.fields {
        pairs.push((LexicalBoundedMapField::Atom(key), value));
    }
    Ok(match selected_endpoint_pairs(&pairs)? {
        Some(SocketEndpoint::Inet(address)) => Some(address.into()),
        _ => None,
    })
}

/// Inspect the prefix that the current syscall can consume. Beyond that
/// prefix OTP skips empty binaries and leaves remaining data to its wrapper.
pub(super) fn selected_sendmsg_vector(
    args: BifArgs<'_>,
) -> Result<SelectedSendVector, SelectedSendVectorRejection> {
    let limit = usize::try_from(host_iov_max().max(16)).unwrap_or(16);
    let result = args.with_term_ref(4, |value| {
        let mut vector = SelectedSendVector {
            chunks: Vec::new(),
            byte_len: 0,
            has_tail: false,
        };
        let mut count = 0usize;
        let mut inspected_tail_cell = false;
        let mut failure = None;
        let visited = value.visit_list(usize::MAX, |item| {
            let TermRefListItem::Element(item) = item else {
                if inspected_tail_cell {
                    vector.has_tail = true;
                } else {
                    failure = Some(SelectedSendVectorRejection::Invalid);
                }
                return false;
            };
            if count >= limit {
                inspected_tail_cell = true;
                match item.with_binary_bytes(<[u8]>::is_empty) {
                    Ok(Some(true)) => return true,
                    Ok(Some(false) | None) => vector.has_tail = true,
                    Err(error) => {
                        failure = Some(SelectedSendVectorRejection::Exception(
                            selected_option_projection_failure(error),
                        ));
                    }
                }
                return false;
            }
            let bytes = match item.as_binary_bytes() {
                Ok(Some(bytes)) => bytes,
                Ok(None) => {
                    failure = Some(SelectedSendVectorRejection::Invalid);
                    return false;
                }
                Err(error) => {
                    failure = Some(SelectedSendVectorRejection::Exception(
                        selected_option_projection_failure(error),
                    ));
                    return false;
                }
            };
            count += 1;
            let Some(length) = vector
                .byte_len
                .checked_add(bytes.len())
                .filter(|length| *length <= isize::MAX as usize)
            else {
                failure = Some(SelectedSendVectorRejection::Invalid);
                return false;
            };
            vector.byte_len = length;
            if !bytes.is_empty() {
                if vector.chunks.try_reserve(1).is_err() {
                    failure = Some(SelectedSendVectorRejection::Exception(
                        ExceptionSpec::SystemLimit,
                    ));
                    return false;
                }
                vector.chunks.push(bytes);
            }
            true
        });
        if let Some(failure) = failure {
            return Err(failure);
        }
        match visited {
            Ok(RegionSetListVisit::Proper { .. }) => Ok(vector),
            Ok(RegionSetListVisit::Stopped { .. }) if vector.has_tail => Ok(vector),
            Ok(RegionSetListVisit::Improper { .. }) if inspected_tail_cell => {
                vector.has_tail = true;
                Ok(vector)
            }
            Err(error) => Err(SelectedSendVectorRejection::Exception(
                selected_option_projection_failure(error),
            )),
            _ => Err(SelectedSendVectorRejection::Invalid),
        }
    });
    result.unwrap_or_else(|error| {
        Err(SelectedSendVectorRejection::Exception(match error {
            BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation) => {
                ExceptionSpec::SystemLimit
            }
            _ => ExceptionSpec::RustPanic,
        }))
    })
}

pub(super) fn selected_sendmsg_scalar_int(
    value: &dreamvm_term::LexicalSocketScalar,
) -> Option<i32> {
    match value {
        dreamvm_term::LexicalSocketScalar::Integer(value) => i32::try_from(*value).ok(),
        _ => None,
    }
}

pub(super) fn selected_sendmsg_level(value: &dreamvm_term::LexicalSocketScalar) -> Option<i32> {
    match value {
        dreamvm_term::LexicalSocketScalar::Atom(atom) => match atom.as_str() {
            "socket" => Some(libc::SOL_SOCKET),
            "ip" => Some(libc::IPPROTO_IP),
            "ipv6" => Some(libc::IPPROTO_IPV6),
            _ => None,
        },
        _ => selected_sendmsg_scalar_int(value),
    }
}

pub(super) fn selected_sendmsg_type(
    level: i32,
    value: &dreamvm_term::LexicalSocketScalar,
) -> Option<i32> {
    if let Some(number) = selected_sendmsg_scalar_int(value) {
        return Some(number);
    }
    let dreamvm_term::LexicalSocketScalar::Atom(atom) = value else {
        return None;
    };
    #[cfg(target_os = "linux")]
    {
        let kinds: &[i32] = if level == libc::SOL_SOCKET {
            &[
                libc::SCM_CREDENTIALS,
                libc::SCM_RIGHTS,
                libc::SCM_TIMESTAMP,
                libc::SCM_TIMESTAMPNS,
            ]
        } else if level == libc::IPPROTO_IP {
            &[
                libc::IP_TOS,
                libc::IP_TTL,
                libc::IP_RECVTTL,
                libc::IP_PKTINFO,
                libc::IP_ORIGDSTADDR,
                libc::IP_RECVTOS,
                libc::IP_RECVERR,
            ]
        } else if level == libc::IPPROTO_IPV6 {
            &[
                libc::IPV6_PKTINFO,
                libc::IPV6_HOPLIMIT,
                libc::IPV6_TCLASS,
                libc::IPV6_RECVTCLASS,
                libc::IPV6_RECVERR,
                11,
            ]
        } else {
            &[]
        };
        kinds
            .iter()
            .copied()
            .find(|kind| selected_pktoption_name(level, *kind) == Some(atom.as_str()))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (level, atom);
        None
    }
}

pub(super) fn selected_sendmsg_controls(
    controls: Vec<dreamvm_term::LexicalSocketControlMessage>,
    capacity: usize,
) -> Result<Option<Vec<u8>>, ExceptionSpec> {
    use dreamvm_term::{
        LexicalSocketControlData as Data, LexicalSocketControlValue as Value,
        LexicalSocketScalar as Scalar,
    };
    let mut encoded = Vec::new();
    encoded
        .try_reserve_exact(controls.len())
        .map_err(|_| ExceptionSpec::SystemLimit)?;
    for control in controls {
        let Some(level) = selected_sendmsg_level(&control.level) else {
            return Ok(None);
        };
        let Some(kind) = selected_sendmsg_type(level, &control.kind) else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        match (control.data, control.value) {
            (Some(Data::Bytes(data)), None) => bytes = data,
            (Some(Data::Scalar(value)), None) => {
                let number = match value {
                    Scalar::Atom(atom) if atom.as_str() == "true" => Some(1),
                    Scalar::Atom(atom) if atom.as_str() == "false" => Some(0),
                    _ => selected_sendmsg_scalar_int(&value),
                };
                let Some(number) = number else {
                    return Ok(None);
                };
                bytes
                    .try_reserve_exact(4)
                    .map_err(|_| ExceptionSpec::SystemLimit)?;
                bytes.extend_from_slice(&number.to_ne_bytes());
            }
            (None, Some(value)) => {
                let Scalar::Atom(atom) = &control.kind else {
                    return Ok(None);
                };
                let name = atom.as_str();
                if (level == libc::IPPROTO_IP && name == "ttl")
                    || (level == libc::IPPROTO_IPV6 && matches!(name, "hoplimit" | "tclass"))
                {
                    let Value::Scalar(value) = value else {
                        return Ok(None);
                    };
                    let Some(number) = selected_sendmsg_scalar_int(&value) else {
                        return Ok(None);
                    };
                    bytes
                        .try_reserve_exact(4)
                        .map_err(|_| ExceptionSpec::SystemLimit)?;
                    bytes.extend_from_slice(&number.to_ne_bytes());
                } else if level == libc::IPPROTO_IP && name == "tos" {
                    let Some(number) = selected_sendmsg_tos(&value) else {
                        return Ok(None);
                    };
                    bytes
                        .try_reserve_exact(4)
                        .map_err(|_| ExceptionSpec::SystemLimit)?;
                    bytes.extend_from_slice(&number.to_ne_bytes());
                } else if level == libc::SOL_SOCKET && matches!(name, "timestamp" | "timestampns") {
                    let Value::Fields(fields) = value else {
                        return Ok(None);
                    };
                    let integer = |name| {
                        fields.iter().find_map(|(key, value)| match value {
                            Scalar::Integer(value) if key.as_str() == name => Some(*value),
                            _ => None,
                        })
                    };
                    let (Some(seconds), Some(fraction)) = (
                        integer("sec"),
                        integer(if name == "timestamp" { "usec" } else { "nsec" }),
                    ) else {
                        return Ok(None);
                    };
                    bytes = match crate::raw_sockopt::sendmsg_time_payload(
                        seconds,
                        fraction,
                        name == "timestampns",
                    ) {
                        Ok(Some(bytes)) => bytes,
                        Ok(None) => return Ok(None),
                        Err(_) => return Err(ExceptionSpec::SystemLimit),
                    };
                } else {
                    return Ok(None);
                }
            }
            _ => return Ok(None),
        }
        encoded.push(crate::raw_sockopt::SendControl {
            level,
            kind,
            data: bytes,
        });
    }
    crate::raw_sockopt::sendmsg_control(&encoded, capacity).map_err(|_| ExceptionSpec::SystemLimit)
}

pub(super) fn selected_sendmsg_tos(value: &dreamvm_term::LexicalSocketControlValue) -> Option<i32> {
    use dreamvm_term::{LexicalSocketControlValue as Value, LexicalSocketScalar as Scalar};
    match value {
        Value::Scalar(Scalar::Integer(value)) => i32::try_from(*value).ok(),
        Value::Scalar(Scalar::Atom(atom)) => ip_tos_code(IP_TOS_LEGACY_CODES, atom.as_str())
            .filter(|_| atom.as_str() != "default")
            .map(|value| value << 1)
            .or_else(|| ip_tos_code(IP_TOS_DSCP_CODES, atom.as_str()).map(|value| value << 2)),
        Value::Fields(fields) => {
            let field = |name| {
                fields
                    .iter()
                    .find_map(|(key, value)| (key.as_str() == name).then_some(value))
            };
            let decode = |value: Option<&Scalar>, codes: &[(&str, i32)]| match value {
                Some(Scalar::Atom(atom)) => ip_tos_code(codes, atom.as_str()),
                Some(Scalar::Integer(value)) => u32::try_from(*value)
                    .ok()
                    .map(|value| i32::from(value as u8)),
                _ => None,
            };
            let precedence = decode(field("precedence"), IP_TOS_PRECEDENCE_CODES)?;
            let tos = decode(field("tos"), IP_TOS_LEGACY_CODES)?;
            Some(((precedence << 5) & 0xe0) | ((tos << 1) & 0x1e))
        }
        _ => None,
    }
}

pub(super) fn selected_try_sendmsg_now(
    slot: &Slot,
    vector: &SelectedSendVector,
    flags: i32,
    address: Option<&socket2::SockAddr>,
    control: &[u8],
) -> Result<WriteNow, &'static str> {
    use std::os::fd::AsRawFd;
    let state = slot.state.lock().expect("socket slot poisoned");
    let fd = match &*state {
        SockState::Closed => return Err("closed"),
        SockState::Connecting(_)
        | SockState::Nonowning {
            connecting: true, ..
        } => return Err("state"),
        SockState::Raw(socket) => socket.as_raw_fd(),
        SockState::Udp(socket) => socket.as_fd().as_raw_fd(),
        SockState::Listener(listener) => listener.as_fd().as_raw_fd(),
        SockState::Nonowning { descriptor, .. } => descriptor.0,
        SockState::Stream(stream) => {
            let write = stream
                .wr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(write) = write.as_ref() else {
                return Err("closed");
            };
            return Ok(selected_sendto_attempt(
                crate::raw_sockopt::sendmsg_ordinal(
                    write.as_fd().as_raw_fd(),
                    &vector.chunks,
                    flags,
                    address,
                    control,
                ),
                vector.byte_len,
            ));
        }
    };
    Ok(selected_sendto_attempt(
        crate::raw_sockopt::sendmsg_ordinal(fd, &vector.chunks, flags, address, control),
        vector.byte_len,
    ))
}

pub(super) fn selected_recv_bytes_result<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    tag: &'static str,
    bytes: Vec<u8>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.return_built(args, &[], move |builder| {
        let tag = builder.atom(Atom::known(tag))?;
        let bytes = builder.binary(bytes)?;
        let result = builder.tuple(&[tag, bytes])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

pub(super) fn selected_recv_partial<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    tag: &'static str,
    bytes: Vec<u8>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if bytes.is_empty() {
        call.return_atom(args, Atom::known(tag))
            .unwrap_or_else(|failure| {
                selected_socket_raise(call, selected_socket_install_failure(failure))
            })
    } else {
        selected_recv_bytes_result(call, args, tag, bytes)
    }
}

pub(super) fn selected_recv_error<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    reason: &'static str,
    bytes: Vec<u8>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    if bytes.is_empty() {
        return selected_open_result(call, args, "error", reason);
    }
    call.return_built(args, &[], move |builder| {
        let error = builder.atom(Atom::known("error"))?;
        let reason = builder.atom(Atom::known(reason))?;
        let bytes = builder.binary(bytes)?;
        let detail = builder.tuple(&[reason, bytes])?;
        let result = builder.tuple(&[error, detail])?;
        builder.select(result)
    })
    .unwrap_or_else(|failure| selected_socket_raise(call, selected_socket_install_failure(failure)))
}

pub(super) enum SelectedRecvHandle {
    Poll,
    Select {
        reference: dreamvm_term::Ref,
        key: RefKey,
    },
}

pub(super) fn selected_recv_handle_arg(
    args: BifArgs<'_>,
    registry: &PrimSocketRegistry,
) -> Result<SelectedRecvHandle, ExceptionSpec> {
    selected_recv_handle_arg_at(args, registry, 3)
}

pub(super) fn selected_recv_handle_arg_at(
    args: BifArgs<'_>,
    registry: &PrimSocketRegistry,
    ordinal: usize,
) -> Result<SelectedRecvHandle, ExceptionSpec> {
    if selected_socket_atom_arg(args, ordinal)?.is_some_and(|atom| atom.as_str() == "zero") {
        return Ok(SelectedRecvHandle::Poll);
    }
    let reference = selected_select_handle_arg(args, ordinal)?.ok_or(ExceptionSpec::Badarg)?;
    let key = selected_socket_select_ref_key(&reference, registry)?;
    Ok(SelectedRecvHandle::Select { reference, key })
}

/// Private OTP receive leaf. A select request retains only its canonical
/// handle and source-free stream owner while the caller waits; bytes returned
/// by the host syscall enter the destination builder as owned binary data.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_recv",
    arity = 4,
    cost = 20,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_recv_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    if matches!(
        slot.typ,
        SockType::Dgram | SockType::Raw | SockType::SeqPacket
    ) {
        return socket_recvfrom_selected::receive_binary(call, args);
    }
    let handle = match selected_recv_handle_arg(args, &registry) {
        Ok(handle) => handle,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let length = match args.with_term_ref(1, |value| value.integer_sign_magnitude()) {
        Ok(Ok(RegionSetIntegerSignMagnitude::Nonnegative(length))) => match isize::try_from(length)
        {
            Ok(length) => length as usize,
            Err(_) => return selected_socket_integer_range(call, args, 1),
        },
        Ok(Ok(
            RegionSetIntegerSignMagnitude::Negative(_)
            | RegionSetIntegerSignMagnitude::PositiveOverflow
            | RegionSetIntegerSignMagnitude::NegativeOverflow,
        )) => {
            return selected_socket_integer_range(call, args, 1);
        }
        Ok(Ok(_)) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Ok(Err(RegionSetTermProjectionRejection::Allocation))
        | Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            return selected_socket_raise(call, ExceptionSpec::SystemLimit);
        }
        Ok(Err(_)) | Err(_) => return selected_socket_raise(call, ExceptionSpec::RustPanic),
    };
    let flags = match selected_socket_option_number(args, 2) {
        Ok(Some(flags)) => flags,
        Ok(None) => return selected_socket_integer_range(call, args, 2),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let rd = {
        let state = slot.state.lock().expect("socket slot poisoned");
        match &*state {
            SockState::Stream(stream) => Some(Arc::clone(&stream.rd)),
            SockState::Nonowning { .. } | SockState::Udp(_) => None,
            SockState::Closed => return selected_open_result(call, args, "error", "closed"),
            _ => return selected_open_result(call, args, "error", "enotconn"),
        }
    };
    let zero_plan = slot.zero_length_read_plan();
    let buffers = match if slot.typ.is_message_oriented() {
        prepare_message_read(length, zero_plan.1)
    } else {
        prepare_stream_read(length, zero_plan)
    } {
        Ok(buffers) => buffers,
        Err(()) => return selected_open_result(call, args, "error", "system_limit"),
    };
    let owner = async_bif::owning_pid_attribution();
    let admission = match handle {
        SelectedRecvHandle::Poll => None,
        SelectedRecvHandle::Select { reference, key } => {
            if tokio::runtime::Handle::try_current().is_err() {
                return selected_socket_raise(call, ExceptionSpec::NoRuntime);
            }
            let Some(owner) = owner.as_ref() else {
                return selected_socket_raise(call, ExceptionSpec::NoRuntime);
            };
            if owner.local_parts(&registry.identity_domain).is_none() {
                return selected_socket_raise(call, ExceptionSpec::NoRuntime);
            }
            match admit_operation_ref(
                &slot.read_queue,
                &slot.pending_recv,
                key,
                reference,
                owner.clone(),
            ) {
                QueueAdmission::Waiting(registration) => {
                    let outcome = match call.return_atom(args, Atom::known("select")) {
                        Ok(outcome) => outcome,
                        Err(failure) => {
                            if let Some(registration) = take_owned_queued_select(
                                &slot.read_queue,
                                &slot.pending_recv,
                                &key,
                                Some(owner),
                            ) {
                                cancel_select_registration(&registration);
                            }
                            return selected_socket_raise(
                                call,
                                selected_socket_install_failure(failure),
                            );
                        }
                    };
                    slot.read_selected.store(true, Ordering::Release);
                    arm_selected_recv_ready(&slot, registration);
                    return outcome;
                }
                QueueAdmission::SystemLimit => {
                    return selected_open_result(call, args, "error", "system_limit");
                }
                QueueAdmission::Active(registration) => Some(registration),
            }
        }
    };
    slot.counters
        .lock()
        .expect("socket counters poisoned")
        .read_tries += 1;
    // OTP's read mutex serializes the selectRead option with a completed
    // receive. Hold the descriptor-local option lock through this nonblocking
    // syscall so the completion observes one exact option value.
    let (attempt, select_read) = {
        let otp = slot.otp.lock().expect("socket otp options poisoned");
        (
            match &rd {
                Some(rd) => try_read_now(rd, length, zero_plan, flags, buffers),
                None if slot.typ.is_message_oriented() => {
                    try_message_read(slot.primary_fd, flags, buffers)
                }
                None => try_read_fd(slot.primary_fd, length, zero_plan, flags, buffers),
            },
            otp.select_read,
        )
    };
    match attempt {
        ReadNow::Data(bytes) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_success(bytes.len());
            if select_read && let Some(registration) = admission.as_ref() {
                let outcome = selected_recv_bytes_result(call, args, "select_read", bytes);
                if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                    slot.read_selected.store(true, Ordering::Release);
                    arm_selected_recv_ready(&slot, Arc::clone(registration));
                } else {
                    complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
                }
                return outcome;
            }
            if admission.is_some() {
                complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
            }
            selected_recv_bytes_result(call, args, "ok", bytes)
        }
        ReadNow::Eof(bytes) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_fails += 1;
            if admission.is_some() {
                complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
            }
            selected_recv_error(call, args, "closed", bytes)
        }
        ReadNow::Error(reason, bytes) => {
            slot.counters
                .lock()
                .expect("socket counters poisoned")
                .read_fails += 1;
            if admission.is_some() {
                complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
            }
            selected_recv_error(call, args, reason, bytes)
        }
        ReadNow::WouldBlock(bytes) => {
            if let Some(registration) = admission {
                slot.counters
                    .lock()
                    .expect("socket counters poisoned")
                    .read_waits += 1;
                let outcome = selected_recv_partial(call, args, "select", bytes);
                if matches!(&outcome, dreamvm_bif_traits::NativeOutcome::Return(_)) {
                    slot.read_selected.store(true, Ordering::Release);
                    arm_selected_recv_ready(&slot, registration);
                } else {
                    complete_operation(&slot.read_queue, &slot.pending_recv, owner.as_ref());
                }
                outcome
            } else {
                selected_recv_partial(call, args, "timeout", bytes)
            }
        }
    }
}

/// The selected timeout and explicit-cancel terminal for the private stream
/// select leaves. Removing the exact owner/ref registration also stops its
/// Tokio watcher and advances a queued successor where that operation has a
/// FIFO. `socket.erl` flushes an already sent select after `select_sent`.
#[dreamvm_bif_macro::bif(
    module = "prim_socket",
    name = "nif_cancel",
    arity = 3,
    cost = 3,
    visibility = "private_nif"
)]
pub fn bif_ps_nif_cancel_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let Some(registry) = current_prim_socket_registry() else {
        return selected_socket_raise(call, ExceptionSpec::SystemLimit);
    };
    let key = match selected_socket_key(args, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let Some(slot) = registry.get(&key) else {
        return if registry.closed_info(&key).is_some() {
            selected_open_result(call, args, "error", "closed")
        } else {
            selected_socket_raise(call, ExceptionSpec::Badarg)
        };
    };
    let operation = match selected_socket_atom_arg(args, 1) {
        Ok(Some(operation)) => operation,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let handle = match selected_select_handle_arg(args, 2) {
        Ok(Some(handle)) => handle,
        Ok(None) => return selected_socket_raise(call, ExceptionSpec::Badarg),
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let handle_key = match selected_socket_select_ref_key(&handle, &registry) {
        Ok(key) => key,
        Err(exception) => return selected_socket_raise(call, exception),
    };
    let owner = async_bif::owning_pid_attribution();
    let registration = match operation.as_str() {
        "accept" => take_owned_queued_select(
            &slot.accept_queue,
            &slot.pending_accept,
            &handle_key,
            owner.as_ref(),
        ),
        "connect" => take_owned_select(&slot.pending_connect, &handle_key, owner.as_ref()),
        "recv" | "recvfrom" | "recvmsg" | "recvmmsg" => take_owned_queued_select(
            &slot.read_queue,
            &slot.pending_recv,
            &handle_key,
            owner.as_ref(),
        ),
        "send" | "sendto" | "sendmsg" | "sendv" | "sendfile" => take_owned_queued_select(
            &slot.write_queue,
            &slot.pending_send,
            &handle_key,
            owner.as_ref(),
        ),
        _ => None,
    };
    let result = registration
        .map(|registration| {
            let source = {
                let mut active = slot
                    .active_sendfile
                    .lock()
                    .expect("active sendfile poisoned");
                if active.as_ref().is_some_and(|active| {
                    active.key == handle_key && Arc::ptr_eq(&active.registration, &registration)
                }) {
                    active.take()
                } else {
                    None
                }
            };
            drop(source);
            cancel_select_registration(&registration)
        })
        .unwrap_or(CancelSelectResult::NotFound);
    if operation.as_str() == "connect" && result != CancelSelectResult::NotFound {
        reset_cancelled_connect(&slot);
    }
    let atom = match result {
        CancelSelectResult::Ok => "ok",
        CancelSelectResult::SelectSent => "select_sent",
        CancelSelectResult::NotFound => "not_found",
    };
    call.return_atom(args, Atom::known(atom))
        .unwrap_or_else(|failure| {
            selected_socket_raise(call, selected_socket_install_failure(failure))
        })
}
