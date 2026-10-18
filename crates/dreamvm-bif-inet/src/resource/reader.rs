//! The active-mode reader task and active-frame draining.

use super::*;

pub(super) async fn admit_active_reader_work(
    inner: &SocketInner,
) -> Option<Option<Arc<dreamvm_resources::port_profile::PortActivityToken>>> {
    let Some(source) = inner.port_activity.as_ref() else {
        return Some(None);
    };
    let stopped = inner.shutdown.notified();
    tokio::pin!(stopped);
    stopped.as_mut().enable();
    if inner.closed.load(std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    let token = tokio::select! {
        biased;
        () = &mut stopped => return None,
        token = source.reserve_reader() => token?,
    };
    let _ = token.activate();
    Some(Some(token))
}

pub(super) fn publish_active_terminal(
    inner: &SocketInner,
    tx: &std::sync::mpsc::Sender<dreamvm_resources::socket_delivery::SocketMessage>,
) -> bool {
    let Some(reason) = inner.claim_active_terminal_notice() else {
        return false;
    };
    let message = match reason {
        TerminalReason::Closed => dreamvm_resources::socket_delivery::SocketMessage::Closed,
        TerminalReason::ConnectionReset => {
            dreamvm_resources::socket_delivery::SocketMessage::ErrorThenClosed(
                "econnreset".to_string(),
            )
        }
        TerminalReason::PacketTooLarge => {
            dreamvm_resources::socket_delivery::SocketMessage::ErrorThenClosed(
                "emsgsize".to_string(),
            )
        }
    };
    let _ = tx.send(message);
    true
}

// Poll and retire the original reader under its socket admission account.
// Pinning the original future provides safe projection and cancellation Drop.
pub(super) struct AccountedSocketReader<F> {
    future: Option<Pin<Box<F>>>,
    context: Option<dreamvm_alloc::AccountingContext>,
}

impl<F: std::future::Future> std::future::Future for AccountedSocketReader<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let _scope = this
            .context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        this.future
            .as_mut()
            .expect("original socket reader remains until retirement")
            .as_mut()
            .poll(cx)
    }
}

impl<F> Drop for AccountedSocketReader<F> {
    fn drop(&mut self) {
        let _scope = self
            .context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        drop(self.future.take());
    }
}

pub fn spawn_socket_reader(
    inner: SocketInner,
    tx: std::sync::mpsc::Sender<dreamvm_resources::socket_delivery::SocketMessage>,
    waker: dreamvm_resources::socket_delivery::SocketDeliveryWaker,
    handle: &tokio::runtime::Handle,
) {
    use dreamvm_resources::socket_delivery::SocketMessage;
    use tokio::io::AsyncReadExt;

    let shutdown = Arc::clone(&inner.shutdown);
    let context = inner.allocation_context.clone();
    let _scope = context
        .as_ref()
        .map(dreamvm_alloc::AccountingContext::enter);
    handle.spawn(AccountedSocketReader {
        context: context.clone(),
        future: Some(Box::pin(async move {
        // Take the read half out of the Option under a single lock acquisition.
        // After this the mutex is released and the loop runs lock-free.
        let mut reader_half: Option<OwnedReadHalf> = {
            let mut guard = inner.read_half.lock().await;
            match guard.take() {
                Some(rh) => Some(rh),
                None => return, // read half already taken (socket closed before reader started)
            }
        };

        let rearm = Arc::clone(&inner.rearm);
        let mut buf = dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Binary, || vec![0u8; 4096]);
        'reader: loop {
            // `{active, once | N}` becomes passive as soon as its framing
            // credit reaches zero. Return the read half before parking so an
            // immediate passive recv cannot mistake reader ownership for a
            // closed descriptor. This task stays alive and takes the same half
            // back when setopts re-arms it; no replacement reader is spawned.
            if inner
                .active_budget
                .load(std::sync::atomic::Ordering::SeqCst)
                == 0
            {
                let owned = reader_half
                    .take()
                    .expect("active reader must own the read half before handoff");
                {
                    let mut guard = inner.read_half.lock().await;
                    debug_assert!(guard.is_none(), "read half has two owners");
                    *guard = Some(owned);
                }
                inner.read_handoff.notify_waiters();

                loop {
                    let rearmed = rearm.notified();
                    tokio::pin!(rearmed);
                    rearmed.as_mut().enable();
                    let stopped = shutdown.notified();
                    tokio::pin!(stopped);
                    stopped.as_mut().enable();

                    if inner.closed.load(std::sync::atomic::Ordering::Acquire)
                        || inner.read_is_terminal()
                    {
                        break 'reader;
                    }
                    if inner
                        .active_budget
                        .load(std::sync::atomic::Ordering::SeqCst)
                        != 0
                    {
                        let mut guard = inner.read_half.lock().await;
                        if inner.closed.load(std::sync::atomic::Ordering::Acquire)
                            || inner.read_is_terminal()
                        {
                            break 'reader;
                        }
                        let Some(owned) = guard.take() else {
                            // Production creates one delivery reader per
                            // socket. Seeing no half after acquiring the lock
                            // means another reader already owns it, so this
                            // task must exit rather than duplicate reads.
                            break 'reader;
                        };
                        reader_half = Some(owned);
                        inner.read_handoff.notify_waiters();
                        break;
                    }

                    tokio::select! {
                        biased;
                        () = &mut stopped => break 'reader,
                        _ = &mut rearmed => {}
                    }
                }

                // The re-arm notification was consumed while this task was
                // parked. Re-frame any raw remainder now, before waiting for
                // fresh network bytes, preserving the established ssh-critical
                // active reactivation behavior.
                let outcome = drain_active_frames_locked(&inner, &[], &tx).await;
                if outcome.packet_error {
                    inner.finish_packet_too_large(IoErrorDelivery::ActiveReader);
                    let _ = publish_active_terminal(&inner, &tx);
                    waker.wake();
                    if inner
                        .exit_on_close
                        .load(std::sync::atomic::Ordering::Relaxed)
                        != 0
                    {
                        let _ = inner.write_half.lock().await.take();
                    }
                    break 'reader;
                }
                if !outcome.alive {
                    break 'reader;
                }
                if outcome.delivered {
                    waker.wake();
                }
                if inner
                    .active_budget
                    .load(std::sync::atomic::Ordering::SeqCst)
                    == 0
                {
                    continue 'reader;
                }
            }

            // Race one read against the shutdown notify and the re-arm poke.
            // Neither branch holds a mutex: the read half is owned directly by
            // this task. A re-arm (an owner `setopts({active, _})` that may also
            // have changed the packet/mode options) re-drains the raw remainder
            // already in `recv_buf` under the now-current options without waiting
            // for fresh bytes -- essential for the ssh handshake, where the
            // client's KEXINIT is already buffered and no new bytes arrive until
            // the server responds.
            // Arm the close broadcast, then read the durable flag: unlike the
            // `notify_one` this used to be, `notify_waiters` stores no permit
            // for a close that fired while this loop was between iterations,
            // so the flag is what carries it. See `SocketInner::closed`.
            let closed = shutdown.notified();
            tokio::pin!(closed);
            closed.as_mut().enable();
            if inner.read_is_terminal() {
                let Some(_activity) = admit_active_reader_work(&inner).await else {
                    break;
                };
                if publish_active_terminal(&inner, &tx) {
                    waker.wake();
                    break;
                }
            }
            if inner.closed.load(std::sync::atomic::Ordering::Acquire) {
                break;
            }
            let read_result = tokio::select! {
                biased;
                () = &mut closed => {
                    // Directional read shutdown only wakes the original reader.
                    // It must observe host EOF through the ordinary read path;
                    // a wake alone has no terminal notice to publish.
                    if !inner.closed.load(std::sync::atomic::Ordering::Acquire)
                        && !inner.read_is_terminal()
                    {
                        continue;
                    }
                    let Some(_activity) = admit_active_reader_work(&inner).await else { break; };
                    if publish_active_terminal(&inner, &tx) {
                        waker.wake();
                    }
                    break;
                },
                _ = rearm.notified() => {
                    let Some(_activity) = admit_active_reader_work(&inner).await else { break; };
                    let outcome = drain_active_frames_locked(&inner, &[], &tx).await;
                    if outcome.packet_error {
                        inner.finish_packet_too_large(IoErrorDelivery::ActiveReader);
                        let _ = publish_active_terminal(&inner, &tx);
                        waker.wake();
                        if inner.exit_on_close.load(std::sync::atomic::Ordering::Relaxed) != 0 {
                            let _ = inner.write_half.lock().await.take();
                        }
                        break;
                    }
                    if !outcome.alive {
                        break; // receiver dropped: socket deregistered.
                    }
                    if outcome.delivered {
                        waker.wake();
                    }
                    continue;
                }
                r = reader_half
                    .as_mut()
                    .expect("armed reader must own the read half")
                    .read(&mut buf) => r,
            };
            let Some(_activity) = admit_active_reader_work(&inner).await else {
                break;
            };
            match read_result {
                Ok(0) => {
                    inner.finish_peer_eof(PeerEofDelivery::ActiveReader);
                    if publish_active_terminal(&inner, &tx) {
                        waker.wake();
                    }

                    // exit_on_close = true (default): also close the write half
                    // so the full socket goes away, matching OTP's
                    // `driver_exit` path (`inet_drv.c:12725`).
                    //
                    // exit_on_close = false: drop only the read half (we break
                    // below and `read_half` drops); the write half stays alive
                    // so the owner can still call gen_tcp:send/2, matching
                    // OTP's `desc_close_read` path (`inet_drv.c:12727`).
                    if inner
                        .exit_on_close
                        .load(std::sync::atomic::Ordering::Relaxed)
                        != 0
                    {
                        // Take and immediately drop the write half to close it.
                        let _ = inner.write_half.lock().await.take();
                    }
                    break;
                }
                Ok(n) => {
                    // Count the wire bytes read for `inet:getstat` (OTP counts
                    // at the driver read level, before framing). One read event
                    // == one `recv_cnt` increment, matching the driver.
                    inner.stats.record_recv(n);
                    // Frame the freshly-read bytes the same way passive `recv`
                    // does, so the active-mode message payload is byte-identical
                    // to the passive result. The current packet mode is read
                    // live (a mid-stream `setopts({packet, _})` takes effect on
                    // the next frame), and framing stops at the active-mode
                    // budget so any remainder is held raw for a later re-frame.
                    let outcome = drain_active_frames_locked(&inner, &buf[..n], &tx).await;
                    if outcome.packet_error {
                        inner.finish_packet_too_large(IoErrorDelivery::ActiveReader);
                        let _ = publish_active_terminal(&inner, &tx);
                        waker.wake();
                        if inner
                            .exit_on_close
                            .load(std::sync::atomic::Ordering::Relaxed)
                            != 0
                        {
                            let _ = inner.write_half.lock().await.take();
                        }
                        break;
                    }
                    if !outcome.alive {
                        break; // receiver dropped: socket deregistered.
                    }
                    // Wake a parked scheduler so it drains the freshly-framed
                    // data promptly. One wake per read event covers the whole
                    // batch of frames pushed above: the scheduler's drain pulls
                    // every buffered message for the socket in a single pass.
                    // This is the active-mode delivery wakeup seam -- without it
                    // a buffered read landing on the reactor thread while the
                    // scheduler is parked idle (`park_for_io`) waits out the
                    // bounded re-poll, stalling timing-sensitive `{active, once}`
                    // protocols (ssh handshakes). Skip the wake when the budget
                    // was exhausted and nothing was delivered (bytes held raw).
                    if outcome.delivered {
                        waker.wake();
                    }
                }
                Err(e) => {
                    let (e, terminal) =
                        inner.finish_io_error(IoDirection::Read, e, IoErrorDelivery::ActiveReader);
                    if terminal {
                        let _ = publish_active_terminal(&inner, &tx);
                    } else {
                        let _ = tx.send(SocketMessage::ErrorThenClosed(crate::classic_error::classic_error_name(&e).to_string()));
                    }
                    waker.wake();
                    if inner
                        .exit_on_close
                        .load(std::sync::atomic::Ordering::Relaxed)
                        != 0
                    {
                        let _ = inner.write_half.lock().await.take();
                    }
                    break;
                }
            }
        }
        // An armed `reader_half` drops here and closes the read side. When the
        // reader is parked passive, the half is back in `inner.read_half` and
        // follows the socket resource lifetime instead.
    })),
    });
}

/// The result of one [`drain_active_frames`] pass.
pub(super) struct DrainOutcome {
    /// `false` once a `tx.send` failed (the delivery channel was dropped, i.e.
    /// the socket was deregistered): the reader loop must exit.
    pub(super) alive: bool,
    /// `true` if at least one message was pushed to the channel this pass, so the
    /// reader should wake a parked scheduler. `false` when the pass only buffered
    /// bytes raw (budget exhausted) -- no wake needed.
    pub(super) delivered: bool,
    /// The current framing header or line exceeded `packet_size`.
    packet_error: bool,
}

#[cfg(test)]
thread_local! {
    pub(super) static ACTIVE_FRAME_PUBLISHED: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn observe_active_frame_publication() {
    let observer = ACTIVE_FRAME_PUBLISHED.with(|slot| slot.borrow_mut().take());
    if let Some(observer) = observer {
        observer();
    }
}

/// Lock the socket's buffer, waiting for any holder, and drain one pass.
pub(super) async fn drain_active_frames_locked(
    inner: &SocketInner,
    new_bytes: &[u8],
    tx: &std::sync::mpsc::Sender<dreamvm_resources::socket_delivery::SocketMessage>,
) -> DrainOutcome {
    let mut leftover = inner.recv_buf.lock().await;
    drain_active_frames(inner, &mut leftover, new_bytes, tx)
}

/// Frame the socket's buffered stream (any `recv_buf` remainder plus
/// `new_bytes`) under its *current* packet / mode options, pushing one
/// [`SocketMessage`] per complete frame, but only up to the current
/// active-mode framing budgets ([`SocketInner::active_budget`]). Any bytes past
/// the budget stay RAW in `recv_buf` for a later re-frame under whatever options
/// are then current.
///
/// The framing mirrors the passive `recv` path exactly:
///
/// - **raw** (`{packet, 0 | raw}`): the buffered bytes pass through as a single
///   `Data(bytes)`, byte-identical to a raw passive `recv(S, 0)`. Routes
///   through `recv_buf` so a remainder held raw by a *prior* framing mode (e.g.
///   ssh's `{packet, line}` version exchange) is flushed on the switch to raw.
/// - **length / line** (`1`/`2`/`4`/`line`/`sunrm`/`tpkt`/`asn1`/`cdr`/`fcgi`):
///   accumulate into the shared `recv_buf` and emit each complete frame as a
///   binary `Framed { payload: <<bin>> }` (list mode: `FramedList(bytes)`).
///   `message_term` wraps it as `{tcp, S, Frame}`, the same payload a passive
///   `recv` returns.
/// - **http / http_bin**: tokenise lines out of `recv_buf`, parse each against
///   the shared `http_state`, and emit the PARSED structure as
///   `FramedHttp { parsed, binary }`. The `{http_request,...}` tuple is built
///   at delivery in `message_term` (owner `Region` installed) so the `http`-mode
///   charlist string fields do not leak off-slot, and delivered as
///   `{http, S, <tuple>}` (OTP `http_request_inetdrv`).
///
/// # Budget gating (OTP parity)
///
/// OTP's inet driver frames lazily: `{active, once}` delivers exactly one packet
/// then holds the rest RAW; a later `setopts` re-frames the remainder under the
/// then-current options. This reader frames eagerly on read, so it must stop at
/// the budget to avoid pre-framing bytes that a subsequent option change should
/// have re-framed. The ssh handshake depends on it (see
/// [`SocketInner::active_budget`]). A budget of `0` (passive / exhausted)
/// buffers `new_bytes` raw and delivers nothing.
///
/// `leftover` is the socket's locked [`SocketInner::recv_buf`]. The caller
/// awaits that lock, so this pass never loses or misframes bytes to a
/// contended buffer. The wait is bounded because every holder either also
/// holds the read half (which the reader owns here, so it is not running) or
/// keeps the lock for a synchronous span with no `.await` (the buffered-frame
/// fast path and the passive receives' pre-read extraction).
///
/// OTP: `tcp_deliver` frames each complete packet out of the driver's
/// accumulation buffer in active mode exactly as the passive path does.
pub(super) fn drain_active_frames(
    inner: &SocketInner,
    leftover: &mut Vec<u8>,
    new_bytes: &[u8],
    tx: &std::sync::mpsc::Sender<dreamvm_resources::socket_delivery::SocketMessage>,
) -> DrainOutcome {
    use dreamvm_resources::socket_delivery::SocketMessage;
    use std::sync::atomic::Ordering;

    let _callback = inner
        .option_callback
        .lock()
        .expect("socket option callback mutex poisoned");
    let packet = inner
        .packet_mode
        .lock()
        .expect("packet_mode mutex poisoned")
        .clone();
    let frame_mode = FrameMode::from_packet_mode(&packet);
    // `{mode, list}` delivers the payload as an Erlang string (list of byte
    // integers) instead of a binary, matching a passive `recv` in list mode.
    // OTP `ssh` reads its `{packet, line}` hello banner this way and matches
    // `"SSH-" ++ _` (`ssh_connection_handler.erl:1154`). Read live so a
    // mid-stream `setopts({mode, _})` takes effect on the next frame.
    let binary_mode = inner.binary_mode.load(Ordering::Relaxed) != 0;
    // `{header, N}` splits the leading N bytes of a binary-mode payload into a
    // list prefix (a no-op in list mode and when N == 0). Read live so a
    // mid-stream `setopts({header, _})` takes effect on the next frame.
    let header = inner.header.load(Ordering::Relaxed);
    // `{deliver, port}` is sampled when the reader turns bytes into one active
    // event, matching the inet driver's descriptor lookup at `tcp_reply_data`.
    // A later setopts must not reshape an event already queued for delivery.
    let deliver_term = inner.deliver_term.load(Ordering::Relaxed) != 0;

    // Current active-mode framing budget: -1 unlimited, 0 passive (hold raw),
    // N>0 = N packets left. Read once per pass.
    let budget = inner.active_budget.load(Ordering::SeqCst);
    let unlimited = budget < 0;

    dreamvm_alloc::with_current_category(dreamvm_alloc::AllocationCategory::Binary, || {
        leftover.extend_from_slice(new_bytes)
    });

    // Passive / exhausted: hold everything raw for a later re-frame (OTP buffers
    // raw in the driver while the socket is passive).
    if budget == 0 {
        return DrainOutcome {
            alive: true,
            delivered: false,
            packet_error: false,
        };
    }

    // Frames left to deliver this pass; `i64::MAX` stands in for unlimited.
    let mut remaining: i64 = if unlimited { i64::MAX } else { budget };
    let mut delivered = false;
    let mut alive = true;

    // Raw / unframed: deliver the whole buffered remainder as one message and
    // spend one credit. `recv_buf` is normally empty for a raw socket, so this
    // is byte-identical to the historical `Data(new_bytes)` shape; when a prior
    // framing mode left a raw remainder, this flushes it under the new options.
    let Some(mode) = frame_mode else {
        let data: Vec<u8> = std::mem::take(leftover);
        if data.is_empty() {
            // A re-arm with nothing buffered: nothing to deliver.
            return DrainOutcome {
                alive: true,
                delivered: false,
                packet_error: false,
            };
        }
        let msg = if !deliver_term {
            port_data_message(data, binary_mode, header)
        } else if binary_mode {
            if header == 0 {
                SocketMessage::Data(data)
            } else {
                SocketMessage::Framed { data, header }
            }
        } else {
            // List mode: carry raw bytes so the charlist is consed in-slot at
            // delivery (GC-reclaimable), not off-slot here on the reader task
            // `message_term` renders it as `{tcp, S, Charlist}`.
            SocketMessage::FramedList(data)
        };
        consume_active_frame_credit(inner);
        alive = send_active_message(inner, tx, msg).is_ok();
        return DrainOutcome {
            alive,
            delivered: true,
            packet_error: false,
        };
    };

    // Read the current line delimiter live (a mid-stream setopts may have
    // changed it). HTTP always uses '\n'; line-mode uses the socket's delimiter.
    let line_delim = inner.line_delimiter.load(Ordering::Relaxed);
    let packet_size = inner.packet_size.load(Ordering::Relaxed);

    match mode {
        FrameMode::Http { binary } => {
            use crate::http_parser::{HttpState, parse_line};
            while remaining > 0 {
                if inner.active_budget.load(Ordering::SeqCst)
                    != if unlimited { -1 } else { remaining }
                {
                    break;
                }
                let line = match dreamvm_alloc::with_current_category(
                    dreamvm_alloc::AllocationCategory::Binary,
                    || {
                        try_extract_frame_limited(
                            leftover,
                            &FrameMode::Http { binary },
                            b'\n',
                            packet_size,
                        )
                    },
                ) {
                    Ok(Some(line)) => line,
                    Ok(None) => break,
                    Err(FrameError::PacketTooLarge) => {
                        leftover.clear();
                        return DrainOutcome {
                            alive: true,
                            delivered,
                            packet_error: true,
                        };
                    }
                };
                if !deliver_term {
                    consume_active_frame_credit(inner);
                    if send_active_message(inner, tx, port_data_message(line, binary_mode, header))
                        .is_err()
                    {
                        alive = false;
                        break;
                    }
                    delivered = true;
                    remaining -= 1;
                    continue;
                }
                let state = match inner.http_state.load(Ordering::Relaxed) {
                    0 => HttpState::StartLine,
                    _ => HttpState::Header,
                };
                let (parsed, next) = parse_line(&line, state);
                inner.http_state.store(
                    match next {
                        HttpState::StartLine => 0,
                        HttpState::Header => 1,
                    },
                    Ordering::Relaxed,
                );
                // Ship the PARSED structure, not a built term: the
                // `{http_request,...}` tuple -- and, in `http` (charlist) mode,
                // its string fields' cons spines -- are built at delivery in
                // `message_term` with the owner's `Region` installed. Building
                // the charlist here on the reader task (no process arena) would
                // strand it in the immortal `Box`-RAII form the Cheney GC never
                // reclaims (the HTTP analogue of the `FramedList`
                // list-mode leak). The parse must stay here -- it advances the
                // shared `http_state` for the next line -- but the term build
                // defers.
                consume_active_frame_credit(inner);
                if tx
                    .send(SocketMessage::FramedHttp { parsed, binary })
                    .is_err()
                {
                    alive = false;
                    break;
                }
                #[cfg(test)]
                observe_active_frame_publication();
                delivered = true;
                remaining -= 1;
            }
        }
        other => {
            while remaining > 0 {
                if inner.active_budget.load(Ordering::SeqCst)
                    != if unlimited { -1 } else { remaining }
                {
                    break;
                }
                let frame = match dreamvm_alloc::with_current_category(
                    dreamvm_alloc::AllocationCategory::Binary,
                    || try_extract_frame_limited(leftover, &other, line_delim, packet_size),
                ) {
                    Ok(Some(frame)) => frame,
                    Ok(None) => break,
                    Err(FrameError::PacketTooLarge) => {
                        leftover.clear();
                        return DrainOutcome {
                            alive: true,
                            delivered,
                            packet_error: true,
                        };
                    }
                };
                // Binary mode: pre-build the (Arc-backed) binary payload. List
                // mode: carry raw bytes so the charlist is consed in-slot at
                // delivery, not off-slot here.
                let msg = if !deliver_term {
                    port_data_message(frame, binary_mode, header)
                } else if binary_mode {
                    SocketMessage::Framed {
                        data: frame,
                        header,
                    }
                } else {
                    SocketMessage::FramedList(frame)
                };
                consume_active_frame_credit(inner);
                if send_active_message(inner, tx, msg).is_err() {
                    alive = false;
                    break;
                }
                delivered = true;
                remaining -= 1;
            }
        }
    }

    // Un-extracted bytes remain raw for the next pass's current options.
    // Every credit is already committed before its frame becomes visible.

    DrainOutcome {
        alive,
        delivered,
        packet_error: false,
    }
}

// Commit the frame's credit before the channel makes it visible. A consumer
// may immediately rearm or make the socket passive after receiving it; there
// must be no later stale write from this framing pass. Update the current
// finite credit rather than overwriting a concurrent arm with a sampled count.
pub(super) fn consume_active_frame_credit(inner: &SocketInner) {
    use std::sync::atomic::Ordering;
    let _ = inner
        .active_budget
        .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |budget| {
            (budget > 0).then_some(budget.saturating_sub(1))
        });
}

// OTP io.c counts driver_output{,2,_binary} bytes before mailbox enqueue.
// erl_drv_output_term does not contribute. The admitted reader retains the
// original port source; explicit close suppresses a closing driver's callback.
#[allow(
    clippy::result_large_err,
    reason = "refusal returns the original admitted socket message without allocating"
)]
pub(super) fn send_active_message(
    inner: &SocketInner,
    tx: &std::sync::mpsc::Sender<dreamvm_resources::socket_delivery::SocketMessage>,
    message: dreamvm_resources::socket_delivery::SocketMessage,
) -> Result<(), std::sync::mpsc::SendError<dreamvm_resources::socket_delivery::SocketMessage>> {
    if let dreamvm_resources::socket_delivery::SocketMessage::PortData { data, .. } = &message
        && !inner.closed.load(std::sync::atomic::Ordering::Acquire)
        && let Some(source) = inner.port_activity.as_ref()
    {
        source.record_driver_input(data.len());
    }
    let result = tx.send(message);
    #[cfg(test)]
    if result.is_ok() {
        observe_active_frame_publication();
    }
    result
}

/// Build one classic inet port-protocol data event without allocating BEAM
/// list cells off-slot. The scheduler applies `mode` / `header` while building
/// the owner-local mailbox term.
pub(super) fn port_data_message(
    data: Vec<u8>,
    binary_mode: bool,
    header: u32,
) -> dreamvm_resources::socket_delivery::SocketMessage {
    dreamvm_resources::socket_delivery::SocketMessage::PortData {
        data,
        list: !binary_mode,
        header,
    }
}

/// Return the cached remote peer address for a socket.
///
/// Connected-socket addresses are immutable; the value is cached at
/// `SocketState::new` from a synchronous `getpeername` call, matching the
/// result OTP's `prim_inet:peername` would return from a live `getpeername`
/// syscall (`lib/kernel/src/inet.erl` `peername/1`). Returns `None` if the
/// address was not available at construction (socket already closed, or OS
/// error -- rare).
pub fn socket_peer_addr(inner: &SocketInner) -> Option<Endpoint> {
    inner
        .socket_fd
        .descriptor()
        .address(true)
        .ok()
        .and_then(socket2_endpoint)
}

/// Return the cached local address for a socket.
///
/// Cached at `SocketState::new` from a synchronous `getsockname` call.
/// OTP's `prim_inet:sockname` calls `getsockname` per-call; the result is
/// identical for a connected socket (`lib/kernel/src/inet.erl` `sockname/1`).
/// Returns `None` if the address was not available at construction.
pub fn socket_local_addr(inner: &SocketInner) -> Option<Endpoint> {
    inner
        .socket_fd
        .descriptor()
        .address(false)
        .ok()
        .and_then(socket2_endpoint)
}
