//! One accepted classic receive belongs to its original descriptor.
//!
//! OTP's inet driver keeps one asynchronous receive even if its waiting caller
//! dies. Completion releases the slot and discards an unclaimed reply. Close
//! remains owned by the original socket and wakes the operation normally.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::task::{Context, Poll};

use dreamvm_error::{ResumeRecipe, TrapCompletion};
use dreamvm_resources::socket_delivery::SocketDeliveryWaker;

use crate::trap::{InetTrapAdmission, InetTrapAdmissionError};

const VACANT: u8 = 0;
const ADMITTED: u8 = 1;
const ATTEMPTED: u8 = 2;

#[derive(Clone, Default)]
pub(crate) struct PassiveReceiveSlot(Arc<AtomicU8>);

impl PassiveReceiveSlot {
    pub(crate) fn admission_pending(&self) -> bool {
        self.0.load(Ordering::Acquire) == ADMITTED
    }

    pub(crate) fn attempted(&self) {
        let _ = self
            .0
            .compare_exchange(ADMITTED, ATTEMPTED, Ordering::AcqRel, Ordering::Acquire);
    }

    pub(crate) fn acquire(&self) -> Option<PassiveReceivePermit> {
        self.0
            .compare_exchange(VACANT, ADMITTED, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| PassiveReceivePermit {
                slot: Arc::clone(&self.0),
                selection: None,
            })
    }
}

pub(crate) struct PassiveReceivePermit {
    slot: Arc<AtomicU8>,
    selection: Option<crate::socket_descriptor::ClassicReadSelection>,
}
impl PassiveReceivePermit {
    pub(crate) fn select_descriptor(
        mut self,
        socket: &Arc<crate::socket_descriptor::ClassicSocket>,
    ) -> Self {
        self.selection = Some(socket.begin_receive());
        self
    }
}

impl Drop for PassiveReceivePermit {
    fn drop(&mut self) {
        // A replacement request cannot inherit the previous token's event.
        drop(self.selection.take());
        self.slot.store(VACANT, Ordering::Release);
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
    let Some(owner) = dreamvm_resources::async_bif::owning_pid_attribution() else {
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
    };
    let handle =
        tokio::runtime::Handle::try_current().map_err(|_| InetTrapAdmissionError::NoRuntime)?;
    let context = dreamvm_alloc::capture_context();
    let _scope = context
        .as_ref()
        .map(dreamvm_alloc::AccountingContext::enter);
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let completion = ReceiveCompletion {
        sender: Some(sender),
        wake: dreamvm_resources::socket_delivery::waker_for_pid(owner),
    };
    let io = AccountedReceive {
        future: Some(Box::pin(io)),
        context: context.clone(),
    };
    // The original descriptor operation survives its result waiter's death.
    // The producer retains only host state, and close ends its original I/O.
    drop(handle.spawn(async move {
        let completion_guard = completion;
        let receive_permit = permit;
        let result = io.await;
        drop(receive_permit);
        let _scope = context
            .as_ref()
            .map(dreamvm_alloc::AccountingContext::enter);
        completion_guard.finish(result);
    }));
    Ok(InetTrapAdmission::Trap(Box::pin(async move {
        let recipe = match receiver.await {
            Ok(result) => build(result),
            Err(_) => dead(),
        };
        TrapCompletion::Resume(recipe)
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource::{AcceptedStream, SocketInner, SocketState};
    use std::time::Duration;

    async fn orphaned_receive() -> (SocketInner, tokio::net::TcpStream) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let connect = tokio::net::TcpStream::connect(listener.local_addr().unwrap());
        let (client, accepted) = tokio::join!(connect, listener.accept());
        let (server, _) = accepted.unwrap();
        let inner = SocketState::new(
            AcceptedStream::Tcp(server),
            None,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        )
        .expect("socket state")
        .clone_inner();
        let permit = inner.passive_receive.acquire().unwrap();
        let receive = inner.clone();
        let (started, entered) = tokio::sync::oneshot::channel();
        let node = erly_symbols::Atom::known("nonode@nohost");
        dreamvm_resources::async_bif::set_current_pid(dreamvm_term::Pid::external(
            erly_symbols::Pid::new(node, 1, 0, 0),
        ));
        let admitted = trap_receive(
            permit,
            async move {
                started.send(()).unwrap();
                tokio::select! {
                    result = crate::resource::socket_recv(&receive, 0) => {
                        assert!(result.is_err(), "the idle original stream closes without data");
                    }
                    () = crate::resource::socket_closed_signal(&receive) => {}
                }
            },
            || (),
            |_| panic!("a retired waiter cannot construct a reply"),
            || panic!("a retired waiter cannot construct a failure"),
        )
        .unwrap();
        dreamvm_resources::async_bif::clear_current_pid();
        let InetTrapAdmission::Trap(waiter) = admitted else {
            panic!("the original caller must own only a result waiter");
        };
        entered.await.unwrap();
        drop(waiter);
        assert!(
            inner.passive_receive.acquire().is_none(),
            "caller retirement cannot release the accepted descriptor operation"
        );
        (inner, client.unwrap())
    }

    #[tokio::test]
    async fn orphan_receive_retires_original_descriptor_after_close() {
        let (inner, client) = orphaned_receive().await;
        let descriptor = Arc::downgrade(&inner.socket_fd);
        crate::resource::socket_close(&inner);
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(permit) = inner.passive_receive.acquire() {
                    drop(permit);
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("close retires the actual receive source");
        drop(inner);
        drop(client);
        assert!(
            descriptor.upgrade().is_none(),
            "no detached source retains the closed descriptor"
        );
    }

    #[test]
    fn runtime_retirement_drops_orphan_receive_and_its_slot() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let (inner, client) = runtime.block_on(orphaned_receive());
        let descriptor = Arc::downgrade(&inner.socket_fd);
        runtime.shutdown_timeout(Duration::from_secs(2));
        assert!(
            inner.passive_receive.acquire().is_some(),
            "runtime retirement drops the original producer's permit"
        );
        drop(inner);
        drop(client);
        assert!(
            descriptor.upgrade().is_none(),
            "runtime teardown retains no orphan descriptor"
        );
    }
}
