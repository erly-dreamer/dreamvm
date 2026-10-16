//! Allocation-scope plumbing for daemon futures.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use dreamvm_alloc::AccountingContext;

/// Keep an original VM scope through future polling and cancellation.
///
/// The scope ends before a pending poll returns. A standalone probe retains
/// no VM allocation owner.
pub(crate) struct AccountedFuture<F> {
    future: Option<Pin<Box<F>>>,
    context: Option<AccountingContext>,
}

impl<F> AccountedFuture<F> {
    pub(crate) fn new(future: F, context: Option<AccountingContext>) -> Self {
        let future = match context.as_ref() {
            Some(context) => context.with_scope(|| Box::pin(future)),
            None => Box::pin(future),
        };
        Self {
            future: Some(future),
            context,
        }
    }
}

impl<F: Future> Future for AccountedFuture<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let _scope = this.context.as_ref().map(AccountingContext::enter);
        this.future
            .as_mut()
            .expect("an accounted future remains until retirement")
            .as_mut()
            .poll(cx)
    }
}

impl<F> Drop for AccountedFuture<F> {
    fn drop(&mut self) {
        let _scope = self.context.as_ref().map(AccountingContext::enter);
        drop(self.future.take());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn accounted_future_restores_ambient_scope_after_pending_and_drop() {
        use dreamvm_alloc::{AllocationCategory, VmAccounting, capture_context};
        use std::sync::Mutex;
        use std::task::{Wake, Waker};

        struct NoopWake;
        impl Wake for NoopWake {
            fn wake(self: Arc<Self>) {}
        }

        struct ScopeProbe(Arc<Mutex<Vec<Option<AllocationCategory>>>>);
        impl Future for ScopeProbe {
            type Output = ();

            fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
                self.0
                    .lock()
                    .expect("scope observations")
                    .push(capture_context().map(|context| context.category()));
                Poll::Pending
            }
        }
        impl Drop for ScopeProbe {
            fn drop(&mut self) {
                self.0
                    .lock()
                    .expect("scope observations")
                    .push(capture_context().map(|context| context.category()));
            }
        }

        let owner = VmAccounting::new();
        let selected = owner.context(AllocationCategory::Other);
        let ambient = owner.context(AllocationCategory::Processes);
        let _ambient = ambient.enter();
        let waker = Waker::from(Arc::new(NoopWake));
        let mut cx = Context::from_waker(&waker);

        let selected_observations = Arc::new(Mutex::new(Vec::new()));
        let mut selected_future = AccountedFuture::new(
            ScopeProbe(Arc::clone(&selected_observations)),
            Some(selected),
        );
        assert!(Pin::new(&mut selected_future).poll(&mut cx).is_pending());
        assert_eq!(
            capture_context().map(|context| context.category()),
            Some(AllocationCategory::Processes)
        );
        drop(selected_future);
        assert_eq!(
            capture_context().map(|context| context.category()),
            Some(AllocationCategory::Processes)
        );
        assert_eq!(
            *selected_observations.lock().expect("scope observations"),
            vec![
                Some(AllocationCategory::Other),
                Some(AllocationCategory::Other)
            ]
        );

        let ambient_observations = Arc::new(Mutex::new(Vec::new()));
        let mut standalone_future =
            AccountedFuture::new(ScopeProbe(Arc::clone(&ambient_observations)), None);
        assert!(Pin::new(&mut standalone_future).poll(&mut cx).is_pending());
        drop(standalone_future);
        assert_eq!(
            *ambient_observations.lock().expect("scope observations"),
            vec![
                Some(AllocationCategory::Processes),
                Some(AllocationCategory::Processes)
            ]
        );
    }
}
