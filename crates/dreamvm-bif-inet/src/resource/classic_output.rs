//! Bounded original TCP command admission before its dormant worker starts.

use super::*;
use std::future::Future;

type WriterLoan =
    Pin<Box<dyn Future<Output = tokio::sync::OwnedMutexGuard<Option<OwnedWriteHalf>>> + Send>>;

/// Original payload and serialization position, prepared before callback entry.
pub(crate) struct PreparedClassicSocketSend {
    inner: SocketInner,
    data: Vec<u8>,
    writer: WriterLoan,
    admitted: Option<ClassicSocketSendAdmission>,
}

struct ClassicSocketSendAdmission {
    pending: Option<PendingSocketSend>,
    half: Option<tokio::sync::OwnedMutexGuard<Option<OwnedWriteHalf>>>,
    written: usize,
    error: Option<std::io::Error>,
    wake_terminal: bool,
    drain: PendingOutputDrain,
}

impl PreparedClassicSocketSend {
    pub(crate) fn prepare(inner: SocketInner, data: Vec<u8>) -> Self {
        let writer = Box::pin(Arc::clone(&inner.write_half).lock_owned());
        Self {
            inner,
            data,
            writer,
            admitted: None,
        }
    }

    /// Admit the original mutex position and at most one nonblocking syscall.
    /// Notice and terminal wake effects stay with the same original worker.
    pub(crate) fn admit(&mut self) {
        assert!(self.admitted.is_none(), "original TCP callback admits once");
        let mut admission = ClassicSocketSendAdmission {
            pending: None,
            half: None,
            written: 0,
            error: None,
            wake_terminal: false,
            drain: PendingOutputDrain::default(),
        };
        let ready = (|| {
            self.inner.preflight_io(IoDirection::Write)?;
            if *self.inner.role.lock().expect("TCP role mutex poisoned") != TcpRole::Connected {
                return Err(std::io::Error::from_raw_os_error(libc::ENOTCONN));
            }
            admission.pending = Some(PendingSocketSend::admit_classic(
                &self.inner,
                self.data.len(),
            )?);
            // This typed poll only registers the original Tokio FIFO mutex
            // position. It does not poll an arbitrary callback or reactor.
            let mut context = Context::from_waker(std::task::Waker::noop());
            let Poll::Ready(half) = self.writer.as_mut().poll(&mut context) else {
                return Ok(());
            };
            admission.half = Some(half);
            let pending = admission.pending.as_mut().expect("same admitted output");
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
                    let (_, drain) = pending.written_deferred(bytes);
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
        self.admitted = Some(admission);
    }

    // Reply custody leaves this object, but the original writer loan does not.
    pub(crate) async fn until_reply(&mut self) -> Result<(), std::io::Error> {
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
        let waits_for_low = pending.wait_for_low;
        self.admitted = Some(admission);
        if !waits_for_low {
            return Ok(());
        }
        loop {
            let pending = self.admitted.as_ref().unwrap().pending.as_ref().unwrap();
            let low = self
                .inner
                .soft_opts
                .lock()
                .expect("soft options mutex poisoned")
                .low_watermark;
            if pending.cohort.is_revoked() || pending.stats.pending_output_bytes() <= u64::from(low)
            {
                return Ok(());
            }
            match self.step().await {
                Ok(true) => {}
                Ok(false) => return Ok(()),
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
            if !self.step().await? {
                std::mem::take(&mut self.admitted.as_mut().unwrap().drain).finish();
                return Ok(());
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
            admission.half = Some(tokio::select! {
                half = self.writer.as_mut() => half,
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
        let mut command = PreparedClassicSocketSend::prepare(inner.clone(), b"alive".to_vec());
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
        peer.read_exact(&mut tail).await.unwrap();
        assert_eq!(&tail, b"alive");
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
        let mut first = PreparedClassicSocketSend::prepare(inner.clone(), b"first".to_vec());
        first.admit();
        let mut second = PreparedClassicSocketSend::prepare(inner.clone(), b"second".to_vec());
        second.admit();
        first.until_reply().await.unwrap();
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
        second.finish().await.unwrap();
        let mut bytes = [0; 11];
        peer.read_exact(&mut bytes).await.unwrap();
        assert_eq!(&bytes, b"firstsecond");
        assert_eq!(inner.stats.pending_output_bytes(), 0);
    }
}
