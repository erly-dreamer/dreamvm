//! One same-process service request admitted through the trusted HostOp FIFO.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Instant;

use dreamvm_messaging::ProcessCallError;
use dreamvm_term::{OwnedTerm, Ref};
use tokio::sync::oneshot;

const ACTIVE: u8 = 0;
const CANCELLED: u8 = 1;
const IDLE: u8 = 2;

/// Cancellation custody for the existing native context intent seat.
///
/// Dropping the waiter only requests cancellation and prompts its owner. The
/// owner acknowledges idle after alias, monitor, selected receive and finite
/// cleanup have settled. This handle never mutates a resident from another
/// execution home.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessRequestControl {
    generation: u64,
    state: AtomicU8,
    idle_waker: Mutex<Option<Waker>>,
}

impl ProcessRequestControl {
    /// Bind cancellation to the original context intent generation.
    #[doc(hidden)]
    pub fn new(generation: u64) -> Arc<Self> {
        Arc::new(Self {
            generation,
            state: AtomicU8::new(ACTIVE),
            idle_waker: Mutex::new(None),
        })
    }

    /// Original context generation, never a replacement request identity.
    #[doc(hidden)]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Mark abandonment without revoking accepted server work.
    #[doc(hidden)]
    pub fn cancel(&self) {
        let _ = self
            .state
            .compare_exchange(ACTIVE, CANCELLED, Ordering::AcqRel, Ordering::Acquire);
    }

    /// Whether the original waiter abandoned this exact operation.
    #[doc(hidden)]
    pub fn is_cancelled(&self) -> bool {
        self.state.load(Ordering::Acquire) == CANCELLED
    }

    /// Whether owner-serviced retirement permits context reuse.
    #[doc(hidden)]
    pub fn is_idle(&self) -> bool {
        self.state.load(Ordering::Acquire) == IDLE
    }

    /// Await actual retirement without blocking an Async execution thread.
    #[doc(hidden)]
    pub fn poll_idle(&self, context: &mut Context<'_>) -> Poll<()> {
        let candidate = context.waker().clone();
        let retired = {
            let mut slot = self.idle_waker.lock().expect("request idle waker poisoned");
            if self.is_idle() {
                return Poll::Ready(());
            }
            if slot
                .as_ref()
                .is_some_and(|waker| waker.will_wake(context.waker()))
            {
                return Poll::Pending;
            }
            slot.replace(candidate)
        };
        // Waker implementations can own arbitrary user destructors.
        drop(retired);
        Poll::Pending
    }

    /// Publish idle after all resident loans and endpoint locks have ended.
    #[doc(hidden)]
    pub fn acknowledge_idle(&self) {
        let wake = {
            let mut slot = self.idle_waker.lock().expect("request idle waker poisoned");
            self.state.store(IDLE, Ordering::Release);
            slot.take()
        };
        if let Some(waker) = wake
            && let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| waker.wake()))
        {
            retire(incident);
        }
    }
}

/// Exact move-only reply or failure delivered after owner cleanup.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessRequestAck(oneshot::Sender<Result<OwnedTerm, ProcessCallError>>);

impl ProcessRequestAck {
    /// Admit the original completion route before request publication.
    #[doc(hidden)]
    pub fn channel() -> (Self, oneshot::Receiver<Result<OwnedTerm, ProcessCallError>>) {
        let (send, receive) = oneshot::channel();
        (Self(send), receive)
    }

    /// Complete outside resident and heap loans. An abandoned result is
    /// retired here without another receive or sequential-trace event.
    #[doc(hidden)]
    pub fn complete(self, result: Result<OwnedTerm, ProcessCallError>) {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if let Err(result) = self.0.send(result) {
                retire(result);
            }
        })) {
            retire(incident);
        }
    }
}

/// One resolved same-pid request and its original source custody.
#[doc(hidden)]
pub struct ProcessRequest {
    /// Context intent identity, including cancellation.
    pub generation: u64,
    /// Single non-priority alias/monitor correlation identity.
    pub reference: Ref,
    /// Resolved route; global/via resolution precedes this transaction.
    pub destination: crate::SendDest,
    /// Original sealed `$gen_call` envelope, preserved through admission refusals.
    pub source: dreamvm_nif::EncodeRecipeTransfer,
    /// One post-resolution deadline for admission, send and reply.
    pub deadline: Option<Instant>,
    /// Same control retained by the context's single intent seat.
    pub control: Arc<ProcessRequestControl>,
    /// Original completion route, reserved before publication.
    pub ack: ProcessRequestAck,
}

/// Fallibly preadmitted storage for one process request crossing host ingress.
///
/// The slot keeps the large, cold request out of the resident effect enums.
/// It is reserved before publication and moves unchanged through the FIFO and
/// any admission retry. Dropping an occupied slot rejects the original
/// request, including its source, cancellation seat and completion route.
#[doc(hidden)]
#[derive(Debug)]
pub struct ProcessRequestStorage(Box<[Option<ProcessRequest>; 1]>);

impl ProcessRequestStorage {
    /// Reserve one empty request slot without making an infallible allocation.
    #[doc(hidden)]
    pub fn try_new() -> Option<Self> {
        let mut slots: Vec<Option<ProcessRequest>> = Vec::new();
        if slots.try_reserve_exact(1).is_err() || slots.capacity() != 1 {
            return None;
        }
        slots.push(None);
        let slots: Box<[Option<ProcessRequest>; 1]> = slots.into_boxed_slice().try_into().ok()?;
        Some(Self(slots))
    }

    /// Install the request into its pre-reserved empty slot.
    ///
    /// # Panics
    ///
    /// Panics if this slot already contains a request.
    #[doc(hidden)]
    pub fn install(&mut self, request: ProcessRequest) {
        assert!(self.0[0].is_none(), "one request fills its storage once");
        self.0[0] = Some(request);
    }

    /// Borrow the request while scheduler admission may still retry it.
    ///
    /// # Panics
    ///
    /// Panics if this storage has not yet been filled or its request was taken.
    #[doc(hidden)]
    pub fn request(&self) -> &ProcessRequest {
        self.0[0]
            .as_ref()
            .expect("published request storage contains one request")
    }

    /// Take the accepted request exactly once, leaving an empty slot behind.
    ///
    /// # Panics
    ///
    /// Panics if this storage has not yet been filled or its request was taken.
    #[doc(hidden)]
    pub fn take(mut self) -> ProcessRequest {
        self.0[0]
            .take()
            .expect("one admitted request leaves its storage exactly once")
    }

    /// Reject and retire the request with the owning ingress outcome.
    ///
    /// # Panics
    ///
    /// Panics if the request's idle-waker lock is poisoned during completion.
    #[doc(hidden)]
    pub fn reject(mut self, error: ProcessCallError) {
        if let Some(request) = self.0[0].take() {
            request.reject(error);
        }
    }
}

impl Drop for ProcessRequestStorage {
    fn drop(&mut self) {
        if let Some(request) = self.0[0].take()
            && let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                request.reject(ProcessCallError::Closed)
            }))
        {
            retire(incident);
        }
    }
}

impl std::fmt::Debug for ProcessRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessRequest")
            .field("generation", &self.generation)
            .field("reference", &self.reference)
            .field("destination", &self.destination)
            .field("deadline", &self.deadline)
            .finish_non_exhaustive()
    }
}

impl ProcessRequest {
    /// Reject unpublished work without exposing a resident reservation.
    ///
    /// # Panics
    ///
    /// Panics if the request's idle-waker lock is poisoned during completion.
    #[doc(hidden)]
    pub fn reject(self, error: ProcessCallError) {
        let Self {
            source,
            destination,
            control,
            ack,
            ..
        } = self;
        retire((source, destination));
        control.acknowledge_idle();
        ack.complete(Err(error));
    }
}

fn retire(value: impl Sized) {
    if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value)))
        && let Err(replacement) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
    {
        std::mem::forget(replacement);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_unconsumed_storage_retires_request_and_completes_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct Tracked(Arc<AtomicUsize>);
        impl Drop for Tracked {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let payload = dreamvm_nif::Resource::new_unregistered(Tracked(Arc::clone(&drops)));
        let domain = dreamvm_term::VmIdentityDomain::new();
        let caller = domain
            .mint_pid(1, 0)
            .expect("the test caller has a local identity");
        let server = domain
            .mint_pid(2, 0)
            .expect("the test server has a local identity");
        let reference = domain
            .mint_ref([1, 0, 0])
            .expect("the request has a local reference");
        let envelope =
            dreamvm_messaging::ProcessRequestEnvelope::new(&caller, &reference, &payload);
        let source = dreamvm_nif::EncodeRecipe::try_from_borrowed_in(&envelope, &domain)
            .unwrap_or_else(|_| panic!("the original request source encodes"))
            .into_transfer();
        let mut storage =
            ProcessRequestStorage::try_new().expect("the request slot is reserved first");
        let control = ProcessRequestControl::new(1);
        let (ack, mut response) = ProcessRequestAck::channel();
        let request = ProcessRequest {
            generation: 1,
            reference,
            destination: crate::SendDest::LocalPid(server),
            source,
            deadline: None,
            control: Arc::clone(&control),
            ack,
        };
        storage.install(request);
        drop(payload);
        assert_eq!(
            drops.load(Ordering::SeqCst),
            0,
            "the request retains its source"
        );

        drop(storage);

        assert_eq!(drops.load(Ordering::SeqCst), 1, "the source retires once");
        assert!(control.is_idle());
        assert!(matches!(
            response
                .try_recv()
                .expect("dropping the holder completes its original reply route"),
            Err(ProcessCallError::Closed)
        ));
        assert!(matches!(
            response.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        ));
    }
}
