//! Fiber TLS infrastructure must not retain a retired VM's heap allocations.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

use dreamvm_alloc::{AllocationCategory, Allocator, VmAccounting};
use dreamvm_fiber::{
    DEFAULT_STACK_BYTES, FiberBuild, FiberFuture, Resume, channel, deposit_pending_fiber,
    selected_normal_completion, take_pending_fiber,
};
use dreamvm_term::VmIdentityDomain;
use futures_util::task::noop_waker_ref;

#[global_allocator]
static GLOBAL: Allocator<std::alloc::System> = Allocator::system();

fn assert_fiber_allocation_lifetime(complete: bool) {
    // Each run starts a fresh VM account on the same still-live thread.
    for _ in 0..2 {
        // Identity fixtures are host inputs; charge fiber construction and
        // the real TLS handoff/cache paths to the account under test.
        let domain = VmIdentityDomain::new();
        let accounting = VmAccounting::new();
        accounting.certify_complete_contexts(GLOBAL.observe_global().unwrap());
        accounting
            .context(AllocationCategory::Processes)
            .with_scope(|| {
                let mut tokens = Vec::new();
                // Keep enough concurrent fibers to fill and overflow the stack
                // cache, rather than repeatedly recycling its first entry.
                for _ in 0..12 {
                    let fiber = FiberFuture::from_body(
                        FiberBuild {
                            label: "allocation-lifetime".to_owned(),
                            stack_bytes: DEFAULT_STACK_BYTES,
                            on_init_ack: None,
                            on_pre_ack_fault: None,
                        },
                        |_fiber| selected_normal_completion(),
                    )
                    .unwrap();
                    fiber.identity_domain_setter()(domain.clone());
                    tokens.push(deposit_pending_fiber(fiber));
                }
                assert!(take_pending_fiber(0).is_none());
                for token in tokens {
                    let mut fiber = take_pending_fiber(token).expect("original pending fiber");
                    if complete {
                        channel::install(Resume::Start);
                        let mut cx = Context::from_waker(noop_waker_ref());
                        let Poll::Ready(result) = Pin::new(&mut fiber).poll(&mut cx) else {
                            panic!("trivial body completes on first poll");
                        };
                        drop(result);
                        assert!(channel::take_down().is_none());
                    }
                    drop(fiber);
                    assert!(take_pending_fiber(token).is_none());
                }
            });
        drop(domain);
        let released = accounting.snapshot().unwrap();
        assert_eq!(released.total, 0, "fiber VM fully retires: {released:?}");
    }
}

#[test]
fn completed_fibers_release_original_vm_allocations() {
    assert_fiber_allocation_lifetime(true);
}

#[test]
fn cancelled_pending_fibers_release_original_vm_allocations() {
    assert_fiber_allocation_lifetime(false);
}
