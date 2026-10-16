//! One accepted classic receive belongs to its original descriptor.
//!
//! OTP's inet driver keeps one asynchronous receive even if its waiting caller
//! dies. Completion releases the slot and discards an unclaimed reply. Close
//! remains owned by the original socket and wakes the operation normally.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

use dreamvm_error::{ResumeRecipe, TrapCompletion};
use dreamvm_resources::socket_delivery::SocketDeliveryWaker;

use crate::trap::{InetTrapAdmission, InetTrapAdmissionError};

#[derive(Clone, Default)]
pub(crate) struct PassiveReceiveSlot(Arc<AtomicBool>);

impl PassiveReceiveSlot {
    pub(crate) fn acquire(&self) -> Option<PassiveReceivePermit> {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| PassiveReceivePermit(Arc::clone(&self.0)))
    }
}

pub(crate) struct PassiveReceivePermit(Arc<AtomicBool>);

impl Drop for PassiveReceivePermit {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct AccountedReceive<F> {
    future: Option<Pin<Box<F>>>,
    context: Option<dreamvm_alloc::AccountingContext>,
}

impl<F: Future> Future for AccountedReceive<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let _scope = this
            .context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        this.future
            .as_mut()
            .expect("accepted receive is retained")
            .as_mut()
            .poll(cx)
    }
}

impl<F> Drop for AccountedReceive<F> {
    fn drop(&mut self) {
        let _scope = self
            .context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        drop(self.future.take());
    }
}

// Closing the result channel precedes the wake even if the producer unwinds.
// Neither the slot nor this completion contains a process or heap capability.
struct ReceiveCompletion<T> {
    sender: Option<tokio::sync::oneshot::Sender<T>>,
    wake: SocketDeliveryWaker,
}

impl<T> ReceiveCompletion<T> {
    fn finish(mut self, result: T) {
        if let Some(sender) = self.sender.take() {
            let _ = sender.send(result);
        }
    }
}

impl<T> Drop for ReceiveCompletion<T> {
    fn drop(&mut self) {
        drop(self.sender.take());
        self.wake.wake();
    }
}

pub(crate) fn trap_receive<F, T, DeadHost, Build, Dead>(
    permit: PassiveReceivePermit,
    io: F,
    off_slot_dead: DeadHost,
    build: Build,
    dead: Dead,
) -> Result<InetTrapAdmission<T>, InetTrapAdmissionError>
where
    F: Future<Output = T> + Send + 'static,
    T: Send + 'static,
    DeadHost: FnOnce() -> T,
    Build: FnOnce(T) -> Box<dyn ResumeRecipe + Send> + Send + 'static,
    Dead: FnOnce() -> Box<dyn ResumeRecipe + Send> + Send + 'static,
{
    if dreamvm_resources::async_bif::owning_pid_attribution().is_none() {
        return crate::trap::trap_io(
            async move {
                let result = io.await;
                drop(permit);
                result
            },
            off_slot_dead,
            build,
            dead,
        );
    }
    let handle =
        tokio::runtime::Handle::try_current().map_err(|_| InetTrapAdmissionError::NoRuntime)?;
    let context = dreamvm_alloc::capture_context();
    let _scope = context
        .as_ref()
        .map(dreamvm_alloc::AccountingContext::enter);
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let completion = ReceiveCompletion {
        sender: Some(sender),
        wake: dreamvm_resources::socket_delivery::waker(),
    };
    let io = AccountedReceive {
        future: Some(Box::pin(io)),
        context: context.clone(),
    };
    // The original descriptor operation survives its result waiter's death.
    // The producer retains only host state, and close ends its original I/O.
    drop(handle.spawn(async move {
        let completion = completion;
        let permit = permit;
        let result = io.await;
        drop(permit);
        let _scope = context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        completion.finish(result);
    }));
    Ok(InetTrapAdmission::Trap(Box::pin(async move {
        let recipe = match receiver.await {
            Ok(result) => build(result),
            Err(_) => dead(),
        };
        TrapCompletion::Resume(recipe)
    })))
}
