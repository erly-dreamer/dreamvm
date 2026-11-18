//! Bounded original TCP command admission before its dormant worker starts.

use super::*;
use std::future::Future;

/// Driver-authored reply, separate from a physical socket errno.
pub(crate) enum ClassicSocketSendReply {
    Ready,
    Timeout,
}

type WriterLoan =
    Pin<Box<dyn Future<Output = tokio::sync::OwnedMutexGuard<Option<OwnedWriteHalf>>> + Send>>;

/// Original payload and serialization position, prepared before callback entry.
pub(crate) struct PreparedClassicSocketSend {
    inner: SocketInner,
    data: Vec<u8>,
    writer: Option<WriterLoan>,
    timeout_zero: bool,
    timer: Option<(crate::classic_tcp_callback::PreparedClassicSendTimer, u64)>,
    admitted: Option<ClassicSocketSendAdmission>,
}

struct ClassicSocketSendAdmission {
    pending: Option<PendingSocketSend>,
    half: Option<tokio::sync::OwnedMutexGuard<Option<OwnedWriteHalf>>>,
    written: usize,
    completed_inline: bool,
    error: Option<std::io::Error>,
    wake_terminal: bool,
    drain: PendingOutputDrain,
}

impl PreparedClassicSocketSend {
    pub(crate) fn prepare(inner: SocketInner, data: Vec<u8>, timeout_zero: bool) -> Self {
        Self {
            inner,
            data,
            writer: None,
            timeout_zero,
            timer: None,
            admitted: None,
        }
    }

    pub(crate) fn prepare_timer(
        &mut self,
        timer: Option<(crate::classic_tcp_callback::PreparedClassicSendTimer, u64)>,
    ) {
        self.timer = timer;
    }

    /// Admit the original mutex position and at most one nonblocking syscall.
    /// Notice and terminal wake effects stay with the same original worker.
    #[cfg(test)]
    pub(crate) fn admit(&mut self) {
        self.admit_impl(None);
    }

    pub(crate) fn admit_caller(
        &mut self,
        caller: &mut Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    ) {
        self.admit_impl(Some(caller));
    }

    fn admit_impl(
        &mut self,
        caller: Option<&mut Option<dreamvm_resources::socket_delivery::PreparedSocketNotice>>,
    ) {
        assert!(self.admitted.is_none(), "original TCP callback admits once");
        let mut admission = ClassicSocketSendAdmission {
            pending: None,
            half: None,
            written: 0,
            completed_inline: false,
            error: None,
            wake_terminal: false,
            drain: PendingOutputDrain::default(),
        };
        let ready = (|| {
            admission.pending = Some(PendingSocketSend::admit_classic(
                &self.inner,
                self.data.len(),
                self.timeout_zero,
                caller,
                &mut self.timer,
                &mut admission.drain,
            )?);
            // Fast-path uncontended FIFO mutex acquisition without boxing a
            // LockOwned future. Only a contended mutex boxes and polls once to
            // register the original Tokio FIFO waiter position.
            match Arc::clone(&self.inner.write_half).try_lock_owned() {
                Ok(half) => {
                    admission.half = Some(half);
                }
                Err(_) => {
                    let mut writer: WriterLoan =
                        Box::pin(Arc::clone(&self.inner.write_half).lock_owned());
                    let mut context = Context::from_waker(std::task::Waker::noop());
                    match writer.as_mut().poll(&mut context) {
                        Poll::Ready(half) => {
                            admission.half = Some(half);
                        }
                        Poll::Pending => {
                            self.writer = Some(writer);
                            return Ok(());
                        }
                    }
                }
            }
            let pending = admission.pending.as_mut().expect("same admitted output");
            if pending.had_pending {
                // tcp_sendv appends to an existing driver queue without a syscall.
                return Ok(());
            }
            if !pending.preflight(&self.inner)? {
                return Ok(());
            }
            let Some(half) = admission.half.as_ref().and_then(|half| half.as_ref()) else {
                return Err(socket_closed_error());
            };
            let Some(result) = pending.try_write(half, &self.data) else {
                return Ok(());
            };
            match result {
                Ok(bytes) if bytes != 0 || self.data.is_empty() => {
                    admission.written = bytes;
                    admission.completed_inline = bytes == self.data.len();
                    let (_, mut drain) = pending.written_deferred(bytes);
                    drain.retired_timer = admission.drain.retired_timer.take();
                    drain.timer_wake = admission.drain.timer_wake.take();
                    drain.retired_caller = admission.drain.retired_caller.take();
                    if admission.drain.reply.is_some() {
                        drain.reply = admission.drain.reply.take();
                    }
                    admission.drain = drain;
                    Ok(())
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    Ok(())
                }
                result => {
                    let error = result.err().unwrap_or_else(|| {
                        std::io::Error::new(
                            std::io::ErrorKind::WriteZero,
                            "socket write returned zero",
                        )
                    });
                    let history = pending
                        .stats
                        .history
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if Arc::ptr_eq(&history.output_cohort, &pending.cohort) {
                        let (error, _, wake) = self.inner.settle_io_error(
                            IoDirection::Write,
                            error,
                            IoErrorDelivery::PassiveCurrent,
                        );
                        admission.wake_terminal = wake;
                        Err(error)
                    } else {
                        Ok(())
                    }
                }
            }
        })();
        admission.error = ready.err();
        if let Some(error) = admission.error.as_ref() {
            if let Some((_, result)) = admission.drain.reply.as_mut() {
                *result = Err(crate::classic_error::classic_error_atom(error));
            }
            if admission
                .pending
                .as_ref()
                .is_none_or(|pending| matches!(pending.reply, ClassicSendReply::Immediate))
            {
                admission.completed_inline = true;
            }
        }
        self.admitted = Some(admission);
    }

    pub(crate) fn completed_synchronously(&self) -> bool {
        self.timer.is_none()
            && self
                .admitted
                .as_ref()
                .is_some_and(|admission| admission.completed_inline && !admission.wake_terminal)
    }

    pub(crate) fn publish_callback_effects(&mut self) {
        // Non-busy admission has no timer. Release its unused storage/notice
        // here, outside Home loans, rather than retaining it behind payload IO.
        let unused_timer = self.timer.take();
        let admission = self.admitted.as_mut().expect("same admitted callback");
        if std::mem::take(&mut admission.wake_terminal) {
            admission.drain.terminal = Some(Arc::clone(&self.inner.shutdown));
        }
        let drain = std::mem::take(&mut admission.drain);
        let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(unused_timer)));
        let published = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drain.finish()));
        retain_output_incidents(retired, published);
    }

    pub(crate) fn settle_current_reply(&self, result: Result<(), erly_symbols::Atom>) {
        let Some(pending) = self
            .admitted
            .as_ref()
            .and_then(|admission| admission.pending.as_ref())
        else {
            return;
        };
        let history = pending
            .stats
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let notice = if Arc::ptr_eq(&history.output_cohort, &pending.cohort) {
            self.inner.tcp_callback.take_caller()
        } else {
            None
        };
        drop(history);
        PendingOutputDrain {
            descriptor_wakes: [None, None],
            retired_timer: None,
            timer_wake: None,
            reply: notice.map(|notice| (notice, result)),
            retired_caller: None,
            terminal: None,
            closing_notify: None,
            retired: None,
            wake: None,
            deferred: None,
            first: None,
            batches: None,
        }
        .finish();
    }

    // Reply custody leaves this object, but the original writer loan does not.
    pub(crate) async fn until_reply(&mut self) -> Result<ClassicSocketSendReply, std::io::Error> {
        let mut admission = self
            .admitted
            .take()
            .expect("Home admits original TCP callback");
        if admission.wake_terminal {
            self.inner.shutdown.notify_waiters();
        }
        if let Some(error) = admission.error.take() {
            return Err(error);
        }
        let pending = admission.pending.as_ref().expect("same admitted output");
        let reply = pending.reply;
        self.admitted = Some(admission);
        match reply {
            ClassicSendReply::Immediate => return Ok(ClassicSocketSendReply::Ready),
            ClassicSendReply::Timeout => return Ok(ClassicSocketSendReply::Timeout),
            ClassicSendReply::LowWatermark => {}
        }
        loop {
            let pending = self.admitted.as_ref().unwrap().pending.as_ref().unwrap();
            let busy = pending
                .stats
                .history
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .output_busy;
            if pending.cohort.is_revoked() || !busy {
                return Ok(ClassicSocketSendReply::Ready);
            }
            match self.step().await {
                Ok(true) => {}
                Ok(false) => return Ok(ClassicSocketSendReply::Ready),
                Err(error) => return Err(error),
            }
        }
    }

    pub(crate) fn has_continuation(&self) -> bool {
        self.admitted
            .as_ref()
            .is_some_and(|admission| admission.pending.is_some())
    }

    pub(crate) async fn finish(mut self) -> Result<(), std::io::Error> {
        loop {
            let drain = std::mem::take(&mut self.admitted.as_mut().unwrap().drain);
            drain.finish();
            match self.step().await {
                Ok(true) => {}
                Ok(false) => {
                    std::mem::take(&mut self.admitted.as_mut().unwrap().drain).finish();
                    return Ok(());
                }
                Err(error) => {
                    self.settle_current_reply(Err(crate::classic_error::classic_error_atom(
                        &error,
                    )));
                    return Err(error);
                }
            }
        }
    }

    async fn step(&mut self) -> Result<bool, std::io::Error> {
        let admission = self.admitted.as_mut().expect("same admitted continuation");
        let pending = admission.pending.as_mut().expect("same admitted output");
        if pending.cohort.is_revoked() || admission.written == self.data.len() {
            return Ok(false);
        }
        if admission.half.is_none() {
            let writer = self
                .writer
                .as_mut()
                .expect("contended writer loan registered its FIFO waiter");
            admission.half = Some(tokio::select! {
                half = writer.as_mut() => half,
                () = pending.cohort.cancelled() => return Ok(false),
                () = socket_closed_signal(&self.inner) => return if pending.cohort.is_revoked() { Ok(false) } else { Err(socket_closed_error()) },
            });
            if !pending.preflight(&self.inner)? {
                return Ok(false);
            }
        }
        let half = admission.half.as_mut().unwrap();
        let Some(socket) = half.as_mut() else {
            return Err(socket_closed_error());
        };
        let result = tokio::select! {
            result = std::future::poll_fn(|cx| pending.poll_write(cx, socket, &self.data[admission.written..])) => result,
            () = pending.cohort.cancelled() => return Ok(false),
            () = output_discarded(&self.inner) => return pending.discard_half(half).map(|()| false),
        };
        match result {
            None => Ok(false),
            Some(Ok(0)) => pending
                .failed(
                    &self.inner,
                    std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "socket write returned zero",
                    ),
                )
                .map(|()| false),
            Some(Ok(bytes)) => {
                admission.written += bytes;
                let (current, drain) = pending.written_deferred(bytes);
                admission.drain = drain;
                Ok(current && admission.written != self.data.len())
            }
            Some(Err(error)) => pending.failed(&self.inner, error).map(|()| false),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::AsyncReadExt;

    fn socket(sender: tokio::net::UnixStream) -> SocketState {
        SocketState::new(
            AcceptedStream::Unix(sender),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .unwrap()
    }

    fn caller_notice(
        registry: &Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
        owner: dreamvm_term::Pid,
        port: dreamvm_term::Port,
        tag: u8,
    ) -> dreamvm_resources::socket_delivery::PreparedSocketNotice {
        let mut decode = dreamvm_etf::SelectedEtfDecodeSession::new(
            vec![131, 97, tag].into_boxed_slice(),
            dreamvm_etf::SelectedEtfDecodeOptions::new(false, false),
            registry.identity_domain().clone(),
            dreamvm_etf::SelectedEtfTermBuildLimits::unlimited(),
        );
        let tag = loop {
            match decode.resume(64) {
                dreamvm_etf::SelectedEtfDecodeProgress::Pending { session, .. } => decode = session,
                dreamvm_etf::SelectedEtfDecodeProgress::Ready { decoded, .. } => {
                    break Arc::new(decoded.into_parts().0);
                }
                _ => panic!("the original scalar caller tag must decode"),
            }
        };
        registry
            .prepare_inet_reply_notice(owner, port, tag)
            .unwrap()
    }

    #[tokio::test]
    async fn busy_timer_storage_survives_other_admissions_and_finishes_current_caller() {
        let (sender, _peer) = tokio::net::UnixStream::pair().unwrap();
        let state = socket(sender);
        let inner = state.clone_inner();
        inner
            .tcp_callback
            .bind_runtime(&tokio::runtime::Handle::current());
        let registry = Arc::new(
            dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(
                dreamvm_term::VmIdentityDomain::new(),
            ),
        );
        let owner = registry.identity_domain().mint_pid(1, 0).unwrap();
        let current = registry.identity_domain().mint_pid(2, 0).unwrap();
        let port = registry.identity_domain().mint_port(1).unwrap();
        let notice = registry
            .prepare_driver_failure_notice(owner.clone(), port.clone(), 0)
            .unwrap();
        let timer = inner.tcp_callback.prepare_send_timer(notice).unwrap();
        // Another original request can consume its own storage while this
        // prepared command still owns its reserved, unpublished timer slot.
        inner.tcp_callback.reserve_timers(2).unwrap();
        let later = tokio::time::Instant::now() + Duration::from_secs(60);
        let first_timer = inner.tcp_callback.multi_timer(later);
        let second_timer = inner.tcp_callback.multi_timer(later);
        let held = inner.write_half.lock().await;
        let mut first = PreparedClassicSocketSend::prepare(inner.clone(), b"one".to_vec(), false);
        let unused = registry
            .prepare_driver_failure_notice(owner.clone(), port.clone(), 0)
            .unwrap();
        first.prepare_timer(Some((
            inner.tcp_callback.prepare_send_timer(unused).unwrap(),
            1,
        )));
        first.admit_caller(&mut Some(caller_notice(
            &registry,
            owner.clone(),
            port.clone(),
            1,
        )));
        first.publish_callback_effects();
        assert!(
            first.timer.is_none(),
            "unused preparation retires before blocked payload IO"
        );
        assert_eq!(registry.drain().len(), 1);
        {
            let mut options = inner.soft_opts.lock().unwrap();
            options.high_watermark = 1;
            options.low_watermark = 0;
        }
        let mut busy = PreparedClassicSocketSend::prepare(inner.clone(), b"two".to_vec(), false);
        busy.prepare_timer(Some((timer, 1)));
        busy.admit_caller(&mut Some(caller_notice(&registry, owner, port.clone(), 2)));
        busy.publish_callback_effects();
        assert!(registry.drain().is_empty());
        assert!(inner.stats.history.lock().unwrap().status_busy);
        // init_caller replaces the reply independently of the payload whose
        // busy transition installed the timer. The overwritten ref stays pending.
        drop(inner.tcp_callback.replace_caller(Some(caller_notice(
            &registry,
            current.clone(),
            port,
            3,
        ))));
        tokio::time::timeout(
            Duration::from_secs(3),
            std::future::poll_fn(|cx| inner.tcp_callback.poll_alarm(cx)),
        )
        .await
        .unwrap();
        let Some(crate::ClassicTcpTimeout::Send(failure)) = inner.tcp_callback.pop_multi() else {
            panic!("the actual busy timer must precede the later request timers");
        };
        prepare_send_timeout(&inner, failure, None).finish();
        inner.tcp_callback.finish_multi();
        let replies = registry.drain();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].owner, current);
        assert!(!inner.stats.history.lock().unwrap().output_busy);
        assert!(!inner.stats.history.lock().unwrap().status_busy);
        assert_eq!(inner.stats.pending_output_bytes(), 6);
        assert_eq!(inner.tcp_callback.alarm_deadline(), Some(later));
        let Some(crate::ClassicTcpTimeout::Request(key)) = inner.tcp_callback.pop_multi() else {
            panic!("the equal-deadline request entry must remain original");
        };
        assert!(second_timer.matches(&key));
        assert!(!first_timer.matches(&key));
        inner.tcp_callback.finish_multi();
        drop((busy, first, held, second_timer, first_timer));
    }

    #[tokio::test]
    async fn actual_low_water_removes_send_head_and_restores_original_request_alarm() {
        let (sender, mut peer) = tokio::net::UnixStream::pair().unwrap();
        let state = socket(sender);
        let inner = state.clone_inner();
        inner
            .tcp_callback
            .bind_runtime(&tokio::runtime::Handle::current());
        let registry = Arc::new(
            dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(
                dreamvm_term::VmIdentityDomain::new(),
            ),
        );
        let owner = registry.identity_domain().mint_pid(1, 0).unwrap();
        let port = registry.identity_domain().mint_port(1).unwrap();
        let held = inner.write_half.lock().await;
        let mut first = PreparedClassicSocketSend::prepare(inner.clone(), b"one".to_vec(), false);
        first.admit_caller(&mut Some(caller_notice(
            &registry,
            owner.clone(),
            port.clone(),
            1,
        )));
        first.publish_callback_effects();
        assert_eq!(registry.drain().len(), 1);
        {
            let mut options = inner.soft_opts.lock().unwrap();
            options.high_watermark = 1;
            options.low_watermark = 0;
        }
        let failure = registry
            .prepare_driver_failure_notice(owner.clone(), port.clone(), 0)
            .unwrap();
        let timer = inner.tcp_callback.prepare_send_timer(failure).unwrap();
        let mut busy = PreparedClassicSocketSend::prepare(inner.clone(), b"two".to_vec(), false);
        busy.prepare_timer(Some((timer, 30_000)));
        busy.admit_caller(&mut Some(caller_notice(&registry, owner, port, 2)));
        busy.publish_callback_effects();
        inner.tcp_callback.reserve_timers(1).unwrap();
        let remaining = tokio::time::Instant::now() + Duration::from_secs(60);
        let request = inner.tcp_callback.multi_timer(remaining);
        inner
            .tcp_callback
            .set_alarm(Some(Box::pin(tokio::time::sleep(Duration::from_secs(120)))));
        drop(held);
        let first = tokio::spawn(first.finish());
        let busy = tokio::spawn(busy.finish());
        let mut bytes = [0; 6];
        tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), first)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), busy)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(&bytes, b"onetwo");
        assert_eq!(registry.drain().len(), 1);
        assert_eq!(inner.stats.pending_output_bytes(), 0);
        // Removing the actual head, not a reconstructed minimum, replaces
        // even an alarm previously overwritten by a finite CONNECT callback.
        assert_eq!(inner.tcp_callback.alarm_deadline(), Some(remaining));
        drop(request);
        assert_eq!(inner.tcp_callback.alarm_deadline(), None);
    }

    #[tokio::test]
    async fn borrowed_timeout_close_revokes_old_holders_before_same_socket_reuse() {
        use std::os::fd::AsRawFd;
        let (donor, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        donor.set_nonblocking(true).unwrap();
        peer.set_nonblocking(true).unwrap();
        let mut peer = tokio::net::UnixStream::from_std(peer).unwrap();
        let descriptor =
            crate::socket_descriptor::ClassicSocket::new(donor.as_raw_fd(), (5, 1)).unwrap();
        let state = SocketState::new(
            AcceptedStream::External(descriptor),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .unwrap();
        let inner = state.clone_inner();
        inner
            .tcp_callback
            .bind_runtime(&tokio::runtime::Handle::current());
        let registry = Arc::new(
            dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(
                dreamvm_term::VmIdentityDomain::new(),
            ),
        );
        let owner = registry.identity_domain().mint_pid(1, 0).unwrap();
        let port = registry.identity_domain().mint_port(1).unwrap();
        let held = inner.write_half.lock().await;
        let mut first = PreparedClassicSocketSend::prepare(inner.clone(), b"old".to_vec(), false);
        first.admit_caller(&mut Some(caller_notice(
            &registry,
            owner.clone(),
            port.clone(),
            1,
        )));
        first.publish_callback_effects();
        assert_eq!(registry.drain().len(), 1);
        {
            let mut options = inner.soft_opts.lock().unwrap();
            options.high_watermark = 1;
            options.low_watermark = 0;
            options.send_timeout_close = 1;
        }
        let failure = registry
            .prepare_driver_failure_notice(owner.clone(), port.clone(), 0)
            .unwrap();
        let timer = inner.tcp_callback.prepare_send_timer(failure).unwrap();
        let mut busy = PreparedClassicSocketSend::prepare(inner.clone(), b"stale".to_vec(), false);
        busy.prepare_timer(Some((timer, 1)));
        busy.admit_caller(&mut Some(caller_notice(
            &registry,
            owner.clone(),
            port.clone(),
            2,
        )));
        busy.publish_callback_effects();
        inner.recv_buf.lock().await.extend_from_slice(b"incomplete");
        tokio::time::timeout(
            Duration::from_secs(3),
            std::future::poll_fn(|cx| inner.tcp_callback.poll_alarm(cx)),
        )
        .await
        .unwrap();
        let Some(crate::ClassicTcpTimeout::Send(timeout)) = inner.tcp_callback.pop_multi() else {
            panic!("original send timer");
        };
        let buffer = Arc::clone(&inner.recv_buf).lock_owned().await;
        let completion = prepare_send_timeout(&inner, timeout, Some(buffer));
        assert!(completion.cleared_input());
        assert!(
            inner.recv_buf.try_lock().is_err(),
            "loan stays with original contained effects"
        );
        assert_eq!(inner.stats.pending_output_bytes(), 0);
        assert!(inner.socket_fd.prebound());
        assert_eq!(inner.socket_fd.as_raw_fd(), donor.as_raw_fd());
        assert!(!inner.closed.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(*inner.role.lock().unwrap(), TcpRole::Connected);
        completion.finish();
        inner.tcp_callback.finish_multi();
        assert!(inner.recv_buf.try_lock().unwrap().is_empty());
        assert_eq!(registry.drain().iter().filter(|delivery| matches!(
            delivery.message,
            dreamvm_resources::socket_delivery::SocketMessage::InetReply { result: Err(ref error), .. }
                if error.as_str() == "timeout"
        )).count(), 1);
        inner.soft_opts.lock().unwrap().send_timeout_close = 0;
        let mut next = PreparedClassicSocketSend::prepare(inner.clone(), b"alive".to_vec(), false);
        next.admit_caller(&mut Some(caller_notice(&registry, owner, port, 3)));
        next.publish_callback_effects();
        assert_eq!(registry.drain().len(), 1);
        busy.settle_current_reply(Err(erly_symbols::Atom::known("closed")));
        drop((first, busy));
        assert_eq!(inner.stats.pending_output_bytes(), 5);
        drop(held);
        tokio::time::timeout(Duration::from_secs(3), next.finish())
            .await
            .unwrap()
            .unwrap();
        let mut bytes = [0; 5];
        tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&bytes, b"alive");
        assert_eq!(inner.stats.pending_output_bytes(), 0);
    }

    #[tokio::test]
    async fn revoked_callback_cannot_finish_the_replacement_current_caller() {
        let (sender, mut peer) = tokio::net::UnixStream::pair().unwrap();
        let state = socket(sender);
        let inner = state.clone_inner();
        let registry = Arc::new(
            dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(
                dreamvm_term::VmIdentityDomain::new(),
            ),
        );
        let first_owner = registry.identity_domain().mint_pid(1, 0).unwrap();
        let current_owner = registry.identity_domain().mint_pid(2, 0).unwrap();
        let port = registry.identity_domain().mint_port(1).unwrap();
        let held = inner.write_half.lock().await;
        let mut first = PreparedClassicSocketSend::prepare(inner.clone(), b"old".to_vec(), false);
        let mut notice = Some(caller_notice(
            &registry,
            first_owner.clone(),
            port.clone(),
            1,
        ));
        first.admit_caller(&mut notice);
        assert!(notice.is_none());
        assert!(registry.drain().is_empty());
        first.publish_callback_effects();
        assert_eq!(registry.drain().len(), 1);
        {
            let mut options = inner.soft_opts.lock().unwrap();
            options.high_watermark = 1;
            options.low_watermark = 0;
        }
        let mut old = PreparedClassicSocketSend::prepare(inner.clone(), b"tail".to_vec(), false);
        let mut notice = Some(caller_notice(
            &registry,
            first_owner.clone(),
            port.clone(),
            2,
        ));
        old.admit_caller(&mut notice);
        old.publish_callback_effects();
        assert!(registry.drain().is_empty());
        PreparedSocketOutputClear::prepare(&inner).clear();
        let mut next = PreparedClassicSocketSend::prepare(inner.clone(), b"one".to_vec(), false);
        let mut notice = Some(caller_notice(&registry, first_owner, port.clone(), 3));
        next.admit_caller(&mut notice);
        next.publish_callback_effects();
        assert_eq!(registry.drain().len(), 1);
        let mut current = PreparedClassicSocketSend::prepare(inner.clone(), b"two".to_vec(), false);
        let mut notice = Some(caller_notice(&registry, current_owner.clone(), port, 4));
        current.admit_caller(&mut notice);
        current.publish_callback_effects();
        assert!(registry.drain().is_empty());
        old.settle_current_reply(Err(erly_symbols::Atom::known("timeout")));
        drop(old);
        drop(first);
        assert_eq!(inner.stats.pending_output_bytes(), 6);
        assert!(registry.drain().is_empty());
        drop(held);
        let first = tokio::spawn(next.finish());
        let second = tokio::spawn(current.finish());
        let mut bytes = [0; 6];
        tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&bytes, b"onetwo");
        tokio::time::timeout(Duration::from_secs(3), first)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), second)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let delivered = registry.drain();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].owner, current_owner);
        assert!(matches!(
            delivered[0].message,
            dreamvm_resources::socket_delivery::SocketMessage::InetReply { result: Ok(()), .. }
        ));
    }

    #[tokio::test]
    async fn abandoned_start_retires_payload_without_finishing_current_reply() {
        let (sender, mut peer) = tokio::net::UnixStream::pair().unwrap();
        let state = socket(sender);
        let inner = state.clone_inner();
        let registry = Arc::new(
            dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(
                dreamvm_term::VmIdentityDomain::new(),
            ),
        );
        let owner = registry.identity_domain().mint_pid(1, 0).unwrap();
        let port = registry.identity_domain().mint_port(1).unwrap();
        let held = inner.write_half.lock().await;
        let mut first = PreparedClassicSocketSend::prepare(inner.clone(), b"old".to_vec(), false);
        let mut notice = Some(caller_notice(&registry, owner.clone(), port.clone(), 1));
        first.admit_caller(&mut notice);
        first.publish_callback_effects();
        assert_eq!(registry.drain().len(), 1);
        {
            let mut options = inner.soft_opts.lock().unwrap();
            options.high_watermark = 1;
            options.low_watermark = 0;
        }
        let mut busy = PreparedClassicSocketSend::prepare(inner.clone(), b"tail".to_vec(), false);
        let mut notice = Some(caller_notice(&registry, owner.clone(), port.clone(), 2));
        busy.admit_caller(&mut notice);
        busy.publish_callback_effects();
        drop(first);
        drop(busy);
        assert_eq!(inner.stats.pending_output_bytes(), 0);
        assert!(
            registry.drain().is_empty(),
            "retirement cannot fabricate a successful callback"
        );
        let mut next = PreparedClassicSocketSend::prepare(inner.clone(), b"alive".to_vec(), false);
        let mut notice = Some(caller_notice(&registry, owner, port, 3));
        next.admit_caller(&mut notice);
        next.publish_callback_effects();
        assert_eq!(registry.drain().len(), 1);
        drop(held);
        let send = tokio::spawn(next.finish());
        let mut bytes = [0; 5];
        tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&bytes, b"alive");
        tokio::time::timeout(Duration::from_secs(3), send)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(registry.drain().is_empty());
    }

    #[tokio::test]
    async fn first_empty_queue_replies_with_same_blocked_write_position() {
        let (sender, mut peer) = tokio::net::UnixStream::pair().unwrap();
        let state = socket(sender);
        let inner = state.clone_inner();
        inner
            .socket_fd
            .descriptor()
            .write_integer_option(libc::SOL_SOCKET, libc::SO_SNDBUF, 4096)
            .unwrap();
        let writer = inner.write_half.lock().await;
        let mut filled = 0;
        loop {
            match writer.as_ref().unwrap().try_write(&[7; 4096]) {
                Ok(n) => {
                    assert!(n != 0);
                    filled += n;
                    assert!(filled <= 1 << 20);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => break,
                other => panic!("bounded physical fill: {other:?}"),
            }
        }
        drop(writer);
        let mut command =
            PreparedClassicSocketSend::prepare(inner.clone(), b"alive".to_vec(), false);
        command.admit();
        tokio::time::timeout(Duration::from_secs(3), command.until_reply())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(inner.stats.pending_output_bytes(), 5);
        assert!(
            inner.write_half.try_lock().is_err(),
            "reply preserves original loan"
        );
        let pending = tokio::spawn(command.finish());
        let mut prefix = vec![0; filled];
        tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut prefix))
            .await
            .unwrap()
            .unwrap();
        assert!(prefix.iter().all(|byte| *byte == 7));
        tokio::time::timeout(Duration::from_secs(3), pending)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let mut tail = [0; 5];
        tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut tail))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&tail, b"alive");
    }

    #[tokio::test]
    async fn stopped_home_releases_blocked_output_with_runtime_alive() {
        let (sender, mut peer) = tokio::net::UnixStream::pair().unwrap();
        let state = socket(sender);
        let inner = state.clone_inner();
        let total = 1 << 20;
        let mut first = PreparedClassicSocketSend::prepare(inner.clone(), vec![7; total], false);
        first.admit();
        let queued = inner.stats.pending_output_bytes();
        assert!(queued > 0 && queued < u64::try_from(total).unwrap());
        let physical = total - usize::try_from(queued).unwrap();
        let mut second =
            PreparedClassicSocketSend::prepare(inner.clone(), b"stale".to_vec(), false);
        second.admit();
        let mut first = Box::pin(first.finish());
        let mut second = Box::pin(second.finish());
        assert!(std::future::poll_fn(|cx| Poll::Ready(first.as_mut().poll(cx).is_pending())).await);
        assert!(
            std::future::poll_fn(|cx| Poll::Ready(second.as_mut().poll(cx).is_pending())).await
        );
        socket_close_classic(&inner, false);
        assert_eq!(inner.stats.pending_output_bytes(), queued + 5);
        stop_output_flush(&inner);
        tokio::time::timeout(Duration::from_secs(3), first)
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), second)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(inner.stats.pending_output_bytes(), 0);
        drop(state);
        drop(inner);
        let mut bytes = Vec::new();
        tokio::time::timeout(Duration::from_secs(3), peer.read_to_end(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(bytes, vec![7; physical]);
        // The borrowed runtime still services work after both old holders retire.
        tokio::task::yield_now().await;
    }

    #[tokio::test]
    async fn blocked_admissions_keep_byte_order_and_busy_reply_keeps_loan() {
        let (sender, mut peer) = tokio::net::UnixStream::pair().unwrap();
        let state = socket(sender);
        state.update_soft_opts(|options| {
            options.high_watermark = 1;
            options.low_watermark = 0;
        });
        let inner = state.clone_inner();
        let held = Arc::clone(&inner.write_half).lock_owned().await;
        let mut first = PreparedClassicSocketSend::prepare(inner.clone(), b"first".to_vec(), false);
        first.admit();
        let mut second =
            PreparedClassicSocketSend::prepare(inner.clone(), b"second".to_vec(), false);
        second.admit();
        tokio::time::timeout(Duration::from_secs(3), first.until_reply())
            .await
            .unwrap()
            .unwrap();
        let mut reply = Box::pin(second.until_reply());
        assert!(std::future::poll_fn(|cx| Poll::Ready(reply.as_mut().poll(cx).is_pending())).await);
        drop(held);
        tokio::time::timeout(Duration::from_secs(3), first.finish())
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), reply)
            .await
            .unwrap()
            .unwrap();
        assert!(
            inner.write_half.try_lock().is_err(),
            "low-water reply retains the same loan"
        );
        tokio::time::timeout(Duration::from_secs(3), second.finish())
            .await
            .unwrap()
            .unwrap();
        let mut bytes = [0; 11];
        tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&bytes, b"firstsecond");
        assert_eq!(inner.stats.pending_output_bytes(), 0);
    }
    #[tokio::test]
    async fn zero_timeout_enqueues_without_busy_or_physical_attempt() {
        let (sender, mut peer) = tokio::net::UnixStream::pair().unwrap();
        let state = socket(sender);
        state.update_soft_opts(|options| {
            options.high_watermark = 1;
            options.low_watermark = 0;
        });
        let inner = state.clone_inner();
        let held = Arc::clone(&inner.write_half).lock_owned().await;
        let mut first = PreparedClassicSocketSend::prepare(inner.clone(), b"a".to_vec(), false);
        first.admit();
        let mut second = PreparedClassicSocketSend::prepare(inner.clone(), b"b".to_vec(), true);
        second.admit();
        assert!(!inner.stats.history.lock().unwrap().output_busy);
        let reply = tokio::time::timeout(Duration::from_secs(3), second.until_reply())
            .await
            .unwrap();
        assert!(matches!(reply.unwrap(), ClassicSocketSendReply::Timeout));
        assert_eq!(inner.stats.pending_output_bytes(), 2);
        let mut bytes = [0; 2];
        assert!(
            peer.try_read(&mut bytes)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock)
        );
        tokio::time::timeout(Duration::from_secs(3), first.until_reply())
            .await
            .unwrap()
            .unwrap();
        drop(held);
        tokio::time::timeout(Duration::from_secs(3), first.finish())
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), second.finish())
            .await
            .unwrap()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&bytes, b"ab");
    }

    #[tokio::test]
    async fn uncontended_send_and_closed_error_complete_synchronously_without_writer_future() {
        let (sender, mut peer) = tokio::net::UnixStream::pair().unwrap();
        let state = socket(sender);
        let inner = state.clone_inner();
        let registry = Arc::new(
            dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(
                dreamvm_term::VmIdentityDomain::new(),
            ),
        );
        let owner = registry.identity_domain().mint_pid(1, 0).unwrap();
        let port = registry.identity_domain().mint_port(1).unwrap();

        let mut command =
            PreparedClassicSocketSend::prepare(inner.clone(), b"fast-inline".to_vec(), false);
        assert!(command.writer.is_none());
        let mut notice = Some(caller_notice(&registry, owner.clone(), port.clone(), 1));
        command.admit_caller(&mut notice);
        assert!(notice.is_none());
        assert!(command.writer.is_none());
        command.publish_callback_effects();
        assert!(command.completed_synchronously());
        drop(command);
        assert!(inner.write_half.try_lock().is_ok());
        assert_eq!(inner.stats.pending_output_bytes(), 0);
        let delivered = registry.drain();
        assert_eq!(delivered.len(), 1);
        assert!(matches!(
            delivered[0].message,
            dreamvm_resources::socket_delivery::SocketMessage::InetReply { result: Ok(()), .. }
        ));
        let mut received = [0; 11];
        tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut received))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&received, b"fast-inline");

        // Contended mutex registers a FIFO waiter and stays asynchronous.
        let held = Arc::clone(&inner.write_half).lock_owned().await;
        let mut contended =
            PreparedClassicSocketSend::prepare(inner.clone(), b"queued".to_vec(), false);
        let mut notice = Some(caller_notice(&registry, owner.clone(), port.clone(), 2));
        contended.admit_caller(&mut notice);
        assert!(contended.writer.is_some());
        contended.publish_callback_effects();
        assert!(!contended.completed_synchronously());
        drop(held);
        tokio::time::timeout(Duration::from_secs(3), contended.finish())
            .await
            .unwrap()
            .unwrap();
        let mut queued = [0; 6];
        tokio::time::timeout(Duration::from_secs(3), peer.read_exact(&mut queued))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&queued, b"queued");
        let _ = registry.drain();

        // Closed write half completes inline with immediate error reply.
        let _ = inner.write_half.lock().await.take();
        let mut closed =
            PreparedClassicSocketSend::prepare(inner.clone(), b"after-close".to_vec(), false);
        let mut notice = Some(caller_notice(&registry, owner, port, 3));
        closed.admit_caller(&mut notice);
        closed.publish_callback_effects();
        assert!(closed.completed_synchronously());
        drop(closed);
        let delivered = registry.drain();
        assert_eq!(delivered.len(), 1);
        assert!(matches!(
            delivered[0].message,
            dreamvm_resources::socket_delivery::SocketMessage::InetReply {
                result: Err(ref reason),
                ..
            } if reason.as_str() == "closed"
        ));
    }
}
