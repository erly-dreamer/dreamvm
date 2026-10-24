//! Timers, send, reply and external process scopes shared by both contexts.

use super::*;

pub(crate) fn fresh_process_ref(
    identity_domain: &dreamvm_term::VmIdentityDomain,
) -> dreamvm_term::Ref {
    let words = ref_counter_words(next_ref_counter());
    identity_domain
        .mint_ref(words)
        .expect("fresh process monitor ref uses valid words")
}

pub(crate) fn timer_dest_to_selected(
    identity_domain: &dreamvm_term::VmIdentityDomain,
    live_node: &NodeName,
    dest: impl IntoDest,
) -> Result<dreamvm_node_substrate::SelectedNativeTimerDestination, ProcessEffectError> {
    use dreamvm_node_substrate::SelectedNativeTimerDestination;

    match dest.into_dest() {
        Dest::Pid(pid) => {
            if pid.local_parts(identity_domain).is_none() {
                return Err(ProcessEffectError::RemoteUnsupported);
            }
            Ok(SelectedNativeTimerDestination::Pid(pid))
        }
        Dest::Name(name) => Ok(SelectedNativeTimerDestination::Name(name)),
        Dest::NameOnNode(name, node) if &node == live_node => {
            Ok(SelectedNativeTimerDestination::Name(name))
        }
        Dest::NameOnNode(..) => Err(ProcessEffectError::RemoteUnsupported),
        Dest::Alias(_) => Err(ProcessEffectError::UnroutableDestination),
        Dest::Global(_) | Dest::Via(..) => Err(ProcessEffectError::UnroutableDestination),
    }
}

/// Lower a Rust duration to the scheduler's relative millisecond clock.
///
/// Zero remains immediate. A nonzero fractional millisecond rounds up so a
/// timer cannot fire earlier than the duration its caller requested. Durations
/// beyond the scheduler's representation saturate.
pub(crate) fn duration_to_relative_ms(duration: Duration) -> u64 {
    if duration.is_zero() {
        return 0;
    }
    let millis = duration.as_nanos().div_ceil(1_000_000);
    u64::try_from(millis).unwrap_or(u64::MAX)
}

/// Cancel-on-drop ownership for one async timer arm.
///
/// The scheduler keeps the prepared timer off-wheel while this guard is armed.
/// Normal completion queues commit and disarms immediately before returning
/// the reference; every earlier drop queues cancellation instead.
pub(super) struct TimerArmCancellationGuard<'a> {
    host_op_tx: &'a RuntimeHostEffects,

    subject: &'a DreamPid,
    reference: Option<DreamRef>,
}

impl<'a> TimerArmCancellationGuard<'a> {
    pub(super) fn new(
        host_op_tx: &'a RuntimeHostEffects,
        subject: &'a DreamPid,
        reference: DreamRef,
    ) -> Self {
        Self {
            host_op_tx,
            subject,
            reference: Some(reference),
        }
    }

    pub(super) fn disarm(&mut self) {
        self.reference.take();
    }
}

impl Drop for TimerArmCancellationGuard<'_> {
    fn drop(&mut self) {
        let Some(reference) = self.reference.take() else {
            return;
        };

        let _ = self.host_op_tx.send_selected_native_timer_access(
            self.subject.clone(),
            reference,
            true,
            None,
        );
    }
}

#[cfg(test)]
mod timer_duration_tests {
    use super::duration_to_relative_ms;
    use std::time::Duration;

    #[test]
    fn duration_lowering_never_shortens_a_timer() {
        assert_eq!(duration_to_relative_ms(Duration::ZERO), 0);
        assert_eq!(duration_to_relative_ms(Duration::from_nanos(1)), 1);
        assert_eq!(duration_to_relative_ms(Duration::from_micros(999)), 1);
        assert_eq!(duration_to_relative_ms(Duration::from_millis(1)), 1);
        assert_eq!(
            duration_to_relative_ms(Duration::from_millis(1) + Duration::from_nanos(1)),
            2
        );
        assert_eq!(
            duration_to_relative_ms(Duration::new(u64::MAX, 999_999_999)),
            u64::MAX
        );
    }
}

pub(crate) fn send_from_process_home<T>(
    from: &DreamPid,
    mailbox: &NativeMailbox,
    host_op_tx: &RuntimeHostEffects,
    dest: impl IntoDest,
    msg: T,
) -> Result<(), ProcessEffectError>
where
    T: Encode + Send + 'static,
{
    mailbox.wait_owner_idle_for_effect(host_op_tx)?;
    let dest = match dest.into_dest() {
        Dest::Pid(pid) if pid.local_parts(host_op_tx.identity_domain()).is_some() => {
            SendDest::LocalPid(pid)
        }
        Dest::Pid(pid) => SendDest::RemotePid(pid),
        Dest::Alias(alias_ref)
            if alias_ref
                .local_parts(host_op_tx.identity_domain())
                .is_some() =>
        {
            SendDest::LocalAliasRef { alias_ref }
        }
        Dest::Alias(alias_ref) => SendDest::AliasRef { alias_ref },
        Dest::Name(name) => SendDest::LocalName(name),
        Dest::NameOnNode(name, node) if node == host_op_tx.live_node() => SendDest::LocalName(name),
        Dest::NameOnNode(name, node) => SendDest::RemoteName { node, name },
        Dest::Global(_) | Dest::Via(..) => {
            return Err(ProcessEffectError::UnroutableDestination);
        }
    };

    {
        let source = SelectedHostSendSource::from_typed(msg);
        host_op_tx
            .send_selected_host_source(from.clone(), dest, source)
            .map_err(|source| {
                crate::retire_selected_host_send_source(source);
                ProcessEffectError::VmStopped
            })
    }
}

pub(super) fn reply_from_process_home<T>(
    from: &DreamPid,
    mailbox: &NativeMailbox,
    host_op_tx: &RuntimeHostEffects,
    reply_to: ReplyTo,
    value: T,
) -> Result<(), ProcessEffectError>
where
    T: Encode + Send + 'static,
{
    mailbox.wait_owner_idle_for_effect(host_op_tx)?;
    let (target, source) = dreamvm_messaging::runtime::into_scoped_node_reply_source(
        reply_to,
        host_op_tx.reply_scope(),
        value,
    )
    .map_err(|failure| ProcessEffectError::ReplyScope(failure.error))?;

    {
        host_op_tx
            .send_selected_reply_source(from.clone(), target, source)
            .map_err(|(_target, source)| {
                crate::retire_selected_node_reply_source(source);
                ProcessEffectError::VmStopped
            })
    }
}

// ---------------------------------------------------------------------------
// The async ctx
// ---------------------------------------------------------------------------

/// A failure to admit or complete an external Rust process scope.
#[derive(Debug, thiserror::Error)]
pub enum ProcessScopeError {
    /// The original process could not start.
    #[error("process scope admission failed: {0}")]
    Spawn(#[from] SpawnError),
    /// The original process exited or its VM stopped before the body returned.
    #[error("process scope closed before its body returned")]
    Closed,
    /// The external body panicked; the same process exits with `rust_panic`.
    #[error("process scope body panicked: {0}")]
    Panicked(String),
}

pub(super) struct ExternalScopeCompletion<F, R> {
    mailbox: Option<Arc<NativeMailbox>>,
    source: Option<F>,
    sender: Option<tokio::sync::oneshot::Sender<Option<Result<(), SelectedNativeExitSource>>>>,
    future: Option<crate::supervise::AccountedFuture<F>>,
    outcome: Option<Result<R, ProcessScopeError>>,
}

impl<F, R> ExternalScopeCompletion<F, R> {
    fn finish(&mut self, outcome: Option<Result<(), SelectedNativeExitSource>>) {
        if let Some(sender) = self.sender.take()
            && let Err(outcome) = sender.send(outcome)
        {
            retire_native_home_value(outcome);
        }
    }
}

impl<F, R> Drop for ExternalScopeCompletion<F, R> {
    fn drop(&mut self) {
        retire_native_home_value(self.source.take());
        retire_native_home_value(self.future.take());
        retire_native_home_value(self.outcome.take());
        if let Some(mailbox) = self.mailbox.as_ref() {
            let retired = {
                mailbox
                    .state
                    .lock()
                    .expect("native receive endpoint poisoned")
                    .scope_waker
                    .take()
            };
            retire_native_home_value(retired);
            let live = mailbox.ensure_live().is_ok();
            self.finish(if live {
                Some(Err(SelectedNativeExitSource::kill()))
            } else {
                None
            });
        }
    }
}

pub(crate) fn with_external_process<R, F>(
    node: &crate::Node,
    body: F,
) -> impl std::future::Future<Output = Result<R, ProcessScopeError>>
where
    F: AsyncFnOnce(&mut AsyncCtx) -> R,
{
    let mut admission = ExternalScopeCompletion::<F, ()> {
        mailbox: None,
        source: Some(body),
        sender: None,
        future: None,
        outcome: None,
    };
    async move {
        use futures_util::FutureExt as _;
        let (context_sender, context_receiver) = tokio::sync::oneshot::channel();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let _process = node
            .spawn_process(ProcessSpec::async_task(move |mut context| async move {
                context.ready();
                if let Err(context) = context_sender.send(context) {
                    retire_native_home_value(context);
                    return Err(SelectedNativeExitSource::kill());
                }
                match receiver.await {
                    Ok(Some(outcome)) => outcome,
                    Ok(None) => raise_process_home_self_exit(),
                    Err(_) => Err(SelectedNativeExitSource::kill()),
                }
            }))
            .await?;
        let mut context = context_receiver
            .await
            .map_err(|_| ProcessScopeError::Closed)?;
        let mailbox = Arc::clone(&context.mailbox);
        let accounting = context
            .ack
            .inner
            .runtime
            .get()
            .and_then(|runtime| runtime.allocation_context())
            .map(|context| context.with_category(dreamvm_alloc::AllocationCategory::Processes));
        let body = admission
            .source
            .take()
            .expect("one scope retains its body before admission");
        drop(admission);
        let future = AssertUnwindSafe(async { body(&mut context).await }).catch_unwind();
        let mut completion = ExternalScopeCompletion {
            mailbox: Some(Arc::clone(&mailbox)),
            source: None,
            sender: Some(sender),
            future: Some(crate::supervise::AccountedFuture::new(future, accounting)),
            outcome: None,
        };
        completion.outcome = Some(tokio::select! {
            biased;
            () = mailbox.scope_closed() => Err(ProcessScopeError::Closed),
            outcome = completion.future.as_mut().expect("one scope owns its original body") => outcome.map_err(|payload| ProcessScopeError::Panicked(payload_string(payload))),
        });
        retire_native_home_value(completion.future.take());
        if mailbox.ensure_live().is_err() {
            retire_native_home_value(completion.outcome.take());
            completion.outcome = Some(Err(ProcessScopeError::Closed));
        }
        let terminal = if mailbox.ensure_live().is_err() {
            None
        } else {
            Some(
                match completion.outcome.as_ref().expect("body has one terminal") {
                    Ok(_) => Ok(()),
                    Err(ProcessScopeError::Panicked(message)) => {
                        Err(SelectedNativeExitSource::rust_panic(message))
                    }
                    Err(_) => Err(SelectedNativeExitSource::kill()),
                },
            )
        };
        completion.finish(terminal);
        mailbox.scope_closed().await;
        let outcome = completion
            .outcome
            .take()
            .expect("one body outcome reaches its caller");
        drop(completion);
        retire_native_home_value(context);
        outcome
    }
}

// ---------------------------------------------------------------------------
// The thread ctx
// ---------------------------------------------------------------------------

#[cfg(test)]
mod external_scope_retirement_tests {
    use super::*;

    #[test]
    fn unpublished_scope_result_retires_under_containment() {
        struct Value(Arc<std::sync::atomic::AtomicUsize>);
        impl Drop for Value {
            fn drop(&mut self) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                panic!("unpublished scope result retirement");
            }
        }
        let drops = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        let completion = ExternalScopeCompletion {
            mailbox: Some(Arc::new(NativeMailbox::default())),
            source: None,
            sender: Some(sender),
            future: Some(crate::supervise::AccountedFuture::new(
                std::future::pending::<()>(),
                None,
            )),
            outcome: Some(Ok(Value(Arc::clone(&drops)))),
        };
        assert!(std::panic::catch_unwind(AssertUnwindSafe(|| drop(completion))).is_ok());
        assert_eq!(drops.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert!(matches!(receiver.try_recv(), Ok(Some(Err(_)))));
    }
}
