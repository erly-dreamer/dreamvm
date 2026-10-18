//! Classic `sendfile` over a socket descriptor.

use super::*;

#[derive(Debug)]
pub(crate) struct ClassicSendfileWorkerUnavailable;

impl std::fmt::Display for ClassicSendfileWorkerUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("sendfile worker unavailable")
    }
}

// The classic sendfile operation owns this socket's existing write-half lock
// for the entire transfer. Reads run on the existing admitted blocking worker;
// writes use the half's ordinary Tokio readiness and terminal state machine.
//
// # Errors
// Returns the exact positioned-read or write error, closure or cancellation.
// Worker refusal occurs without invoking the refused closure.
pub(crate) async fn socket_sendfile_selected<F>(
    inner: SocketInner,
    offset: u64,
    count: u64,
    duplicate: F,
    workers: (
        Arc<dreamvm_resources::blocking_pool::BlockingPoolAccounting>,
        dreamvm_resources::blocking_pool::BlockingAdmission,
    ),
    mut bytes: Vec<u8>,
    cancellation: (
        dreamvm_resources::CancelToken,
        dreamvm_resources::CancelOnDrop,
    ),
) -> Result<u64, std::io::Error>
where
    F: FnOnce() -> Result<std::os::fd::OwnedFd, std::io::Error> + Send + 'static,
{
    use dreamvm_resources::native_trap::submit_pre_admitted_blocking_with;
    use std::os::unix::fs::FileExt;
    let (accounting, mut admission) = workers;
    let (cancel, guard) = cancellation;
    let mut guard = Some(guard);
    let failure = socket_closed_error;
    // Register before checking closure: notify_waiters stores no permit.
    let shutdown = inner.shutdown.notified();
    tokio::pin!(shutdown);
    shutdown.as_mut().enable();
    if inner.closed.load(std::sync::atomic::Ordering::Acquire) {
        drop(guard.take());
        return Err(failure());
    }
    let mut writer = tokio::select! {
        biased;
        _ = &mut shutdown => { drop(guard.take()); return Err(failure()); }
        writer = inner.write_half.lock() => writer,
    };
    inner.preflight_io(IoDirection::Write)?;
    if writer.is_none() || cancel.is_cancelled() {
        return Err(failure());
    }
    let selection = NativeWriteSelection::new(&inner);
    // The worker owns its duplicated input until publication or cancellation.
    let job = submit_pre_admitted_blocking_with(
        Arc::clone(&accounting),
        admission,
        cancel.clone(),
        move |cancel, admission| {
            let result = if cancel.is_cancelled() {
                Err(std::io::Error::from(std::io::ErrorKind::Interrupted))
            } else {
                duplicate().map(std::fs::File::from)
            };
            (result, admission)
        },
    )
    .map_err(|_| std::io::Error::other(ClassicSendfileWorkerUnavailable))?;
    let Some((file, credit)) = (tokio::select! {
        biased;
        _ = &mut shutdown => { drop(guard.take()); return Err(failure()); }
        result = job => result,
    }) else {
        return Err(failure());
    };
    admission = credit;
    let mut file = file?;
    let limit = if count == 0 { i64::MAX as u64 } else { count };
    let mut sent = 0_u64;
    let result = 'transfer: loop {
        if cancel.is_cancelled() {
            break Err(failure());
        }
        if let Err(error) = inner.preflight_io(IoDirection::Write) {
            break Err(error);
        }
        if sent == limit {
            break Ok(sent);
        }
        let take = (limit - sent).min(bytes.len() as u64) as usize;
        let position = match offset.checked_add(sent) {
            Some(value) => value,
            None => break Err(std::io::Error::from(rustix::io::Errno::INVAL)),
        };
        let source = file;
        let job = match submit_pre_admitted_blocking_with(
            Arc::clone(&accounting),
            admission,
            cancel.clone(),
            move |cancel, admission| {
                let result = if cancel.is_cancelled() {
                    Err(std::io::Error::from(std::io::ErrorKind::Interrupted))
                } else {
                    loop {
                        match source.read_at(&mut bytes[..take], position) {
                            Err(error)
                                if error.kind() == std::io::ErrorKind::Interrupted
                                    && !cancel.is_cancelled() =>
                            {
                                continue;
                            }
                            result => break result,
                        }
                    }
                };
                (result, source, bytes, admission)
            },
        ) {
            Ok(job) => job,
            Err(_) => break Err(std::io::Error::other(ClassicSendfileWorkerUnavailable)),
        };
        let Some((read, source, buffer, credit)) = (tokio::select! {
            biased;
            _ = &mut shutdown => { drop(guard.take()); break Err(failure()); }
            result = job => result,
        }) else {
            break Err(failure());
        };
        file = source;
        bytes = buffer;
        admission = credit;
        let read = match read {
            Ok(read) => read,
            Err(error) => break Err(error),
        };
        if read == 0 {
            break Ok(sent);
        }
        let mut consumed = 0;
        while consumed < read {
            if cancel.is_cancelled() {
                break 'transfer Err(failure());
            }
            if let Err(error) = inner.preflight_io(IoDirection::Write) {
                break 'transfer Err(error);
            }
            let Some(half) = writer.as_mut() else {
                break 'transfer Err(failure());
            };
            let written = tokio::select! {
                biased;
                _ = &mut shutdown => { drop(guard.take()); break 'transfer Err(failure()); }
                result = std::future::poll_fn(|cx| selection.poll_write(half, cx, &bytes[consumed..read])) => result,
            };
            match written {
                Ok(0) => break 'transfer Err(std::io::Error::from(std::io::ErrorKind::WriteZero)),
                Ok(written) => {
                    consumed += written;
                    sent += written as u64;
                }
                Err(error) => break 'transfer Err(error),
            }
        }
    };
    // inet_drv tcp_inet_sendfile tracks its reply prefix but does not invoke
    // inet_output_count. Classic sendfile does not count as ordinary sends.
    result.map_err(|error| {
        inner
            .finish_io_error(IoDirection::Write, error, IoErrorDelivery::PassiveCurrent)
            .0
    })
}
