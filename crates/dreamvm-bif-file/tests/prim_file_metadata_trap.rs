//! Scheduler behavior for the retained registered cwd `prim_file` BIF.

#![cfg(all(unix, not(feature = "term-heap-kernel-migration")))]

use dreamvm_bif_file::{BIF_REGISTRY, BifEntry};
use dreamvm_error::NativeOutcome;
use dreamvm_resources::async_bif;
use dreamvm_term::{Pid, ReprView, Term};
use erly_symbols::Atom;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

fn lookup(function: &str, arity: u32) -> &'static BifEntry {
    BIF_REGISTRY
        .iter()
        .find(|entry| {
            entry.module == "prim_file" && entry.function == function && entry.arity == arity
        })
        .unwrap_or_else(|| panic!("prim_file:{function}/{arity} is registered"))
}

fn atom(name: &str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("test atom"))
}

fn test_pid() -> Pid {
    let node = Atom::from_utf8(b"nonode@nohost").expect("test node");
    Pid::external(erly_symbols::Pid::new(node, 2, 0, 0))
}

fn call_attributed(entry: &BifEntry, args: &[Term]) -> NativeOutcome {
    async_bif::set_current_pid(test_pid());
    let outcome = (entry.func)(args);
    async_bif::clear_current_pid();
    outcome
}

fn expect_trap(outcome: NativeOutcome) -> Term {
    let NativeOutcome::Trap(mut trap) = outcome else {
        panic!("attributed filesystem operation must trap");
    };
    let waker = std::task::Waker::noop();
    let mut context = Context::from_waker(waker);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match trap.as_mut().poll(&mut context) {
            Poll::Ready(result) => return result.expect("filesystem trap completes"),
            Poll::Pending if Instant::now() < deadline => std::thread::yield_now(),
            Poll::Pending => panic!("filesystem trap did not complete"),
        }
    }
}

fn assert_tagged(reply: &Term, tag: &str) {
    let ReprView::Tuple(fields) = reply.view() else {
        panic!("filesystem reply must be a tuple");
    };
    assert_eq!(fields.first(), Some(&atom(tag)));
}

#[test]
fn registered_get_cwd_traps() {
    let runtime = tokio::runtime::Runtime::new().expect("test Tokio runtime");
    let _entered = runtime.enter();
    let reply = expect_trap(call_attributed(lookup("get_cwd", 0), &[]));
    assert_tagged(&reply, "ok");
}
