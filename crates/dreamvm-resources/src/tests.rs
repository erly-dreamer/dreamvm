//! Constructed-input unit tests for `dreamvm-resources`.
//!
//! These tests verify the core `Resource<T>` / `ResourceRef` lifecycle:
//! creation, clone, close (explicit and via drop), use-after-close, GC drop
//! coordination, and error semantics.
//!
//! No `.beam` fixtures are needed at A5: this crate is consumed by Erlang
//! BIFs (chunk B3) and the process model (chunk B1); integration testing
//! happens when those consumers land. Differential oracle coverage deferred
//! to chunk C3.

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::thread;
use std::time::Duration;

use crate::{Resource, ResourceError};

// ---------------------------------------------------------------------------
// Test-only resource types
// ---------------------------------------------------------------------------

/// A simple value with no observable Drop behaviour.
#[derive(Debug, PartialEq)]
struct PlainValue(i32);

/// A resource whose Drop can be observed via an atomic counter.
struct Droppable {
    /// Counter incremented exactly once in `Drop`. The `Arc<Mutex<u32>>`
    /// is shared with the test to observe the drop.
    drop_counter: Arc<Mutex<u32>>,
}

impl Drop for Droppable {
    fn drop(&mut self) {
        let mut count = self.drop_counter.lock().unwrap();
        *count += 1;
    }
}

// ---------------------------------------------------------------------------
// Helper
// ---------------------------------------------------------------------------

fn make_droppable() -> (Resource<Droppable>, Arc<Mutex<u32>>) {
    let counter = Arc::new(Mutex::new(0u32));
    let resource = Resource::new(Droppable {
        drop_counter: Arc::clone(&counter),
    });
    (resource, counter)
}

fn drop_count(counter: &Arc<Mutex<u32>>) -> u32 {
    *counter.lock().unwrap()
}

// ---------------------------------------------------------------------------
// Creation
// ---------------------------------------------------------------------------

#[test]
fn new_strong_count_is_one() {
    let r = Resource::new(PlainValue(42));
    assert_eq!(r.strong_count(), 1);
}

#[test]
fn new_resource_is_not_closed() {
    let r = Resource::new(PlainValue(1));
    assert!(!r.is_closed());
}

// ---------------------------------------------------------------------------
// Clone
// ---------------------------------------------------------------------------

#[test]
fn clone_increments_strong_count() {
    let r1 = Resource::new(PlainValue(7));
    let r2 = r1.clone();
    assert_eq!(r1.strong_count(), 2);
    assert_eq!(r2.strong_count(), 2);
}

#[test]
fn dropping_clone_decrements_strong_count() {
    let r1 = Resource::new(PlainValue(7));
    {
        let r2 = r1.clone();
        assert_eq!(r1.strong_count(), 2);
        drop(r2);
    }
    assert_eq!(r1.strong_count(), 1);
}

// ---------------------------------------------------------------------------
// with_value -- access
// ---------------------------------------------------------------------------

#[test]
fn with_value_returns_wrapped_value() {
    let r = Resource::new(PlainValue(99));
    let result = r.with_value(|v| v.0);
    assert_eq!(result, Ok(99));
}

#[test]
fn with_value_sees_same_data_across_clones() {
    let r1 = Resource::new(PlainValue(123));
    let r2 = r1.clone();
    assert_eq!(r1.with_value(|v| v.0), Ok(123));
    assert_eq!(r2.with_value(|v| v.0), Ok(123));
}

// ---------------------------------------------------------------------------
// Drop behaviour -- T::drop runs exactly once
// ---------------------------------------------------------------------------

#[test]
fn drop_runs_on_last_resource_drop() {
    let (r, counter) = make_droppable();
    assert_eq!(
        drop_count(&counter),
        0,
        "should not drop before resource drops"
    );
    drop(r);
    assert_eq!(drop_count(&counter), 1, "T::drop must run exactly once");
}

#[test]
fn drop_runs_only_when_last_clone_drops() {
    let (r1, counter) = make_droppable();
    let r2 = r1.clone();
    drop(r1);
    assert_eq!(
        drop_count(&counter),
        0,
        "T::drop must not run while a clone is still alive"
    );
    drop(r2);
    assert_eq!(
        drop_count(&counter),
        1,
        "T::drop runs after last clone drops"
    );
}

// ---------------------------------------------------------------------------
// Explicit close
// ---------------------------------------------------------------------------

#[test]
fn close_marks_resource_closed() {
    let r1 = Resource::new(PlainValue(0));
    let r2 = r1.clone(); // keep another clone to observe state
    r1.close();
    assert!(
        r2.is_closed(),
        "all clones observe closed state after close"
    );
}

#[test]
fn close_runs_drop_immediately() {
    let (r1, counter) = make_droppable();
    let _r2 = r1.clone(); // hold a clone so Arc refcount doesn't hit zero
    assert_eq!(drop_count(&counter), 0);
    // r1's close should drop T even though _r2 still holds an Arc clone.
    r1.close();
    assert_eq!(
        drop_count(&counter),
        1,
        "T::drop runs immediately on explicit close, not when Arc hits zero"
    );
}

#[test]
fn close_is_idempotent_drop_runs_once() {
    let (r1, counter) = make_droppable();
    let r2 = r1.clone();
    r1.close();
    assert_eq!(drop_count(&counter), 1, "first close runs T::drop");
    r2.close(); // second close on a surviving clone
    assert_eq!(
        drop_count(&counter),
        1,
        "second close must not re-run T::drop"
    );
}

// ---------------------------------------------------------------------------
// Use-after-close error
// ---------------------------------------------------------------------------

#[test]
fn with_value_after_close_returns_already_closed() {
    let r1 = Resource::new(PlainValue(5));
    let r2 = r1.clone();
    r1.close();
    assert_eq!(
        r2.with_value(|v| v.0),
        Err(ResourceError::AlreadyClosed),
        "with_value on a closed resource must return AlreadyClosed"
    );
}

// ---------------------------------------------------------------------------
// ResourceRef -- type-erased handle
// ---------------------------------------------------------------------------

#[test]
fn as_resource_ref_increments_strong_count() {
    let r = Resource::new(PlainValue(3));
    assert_eq!(r.strong_count(), 1);
    let rref = r.as_resource_ref();
    assert_eq!(r.strong_count(), 2);
    assert_eq!(rref.strong_count(), 2);
}

#[test]
fn resource_ref_is_closed_reflects_resource_state() {
    let r = Resource::new(PlainValue(0));
    let rref = r.as_resource_ref();
    assert!(!rref.is_closed());
    r.close();
    assert!(rref.is_closed());
}

#[test]
fn resource_ref_close_marks_resource_closed() {
    let r = Resource::new(PlainValue(0));
    let rref = r.as_resource_ref();
    rref.close();
    assert!(
        r.is_closed(),
        "ResourceRef::close marks the Resource closed"
    );
}

#[test]
fn resource_ref_close_runs_drop_immediately() {
    let (r, counter) = make_droppable();
    let rref = r.as_resource_ref();
    // Hold r alive so Arc refcount stays > 0 after rref.close().
    assert_eq!(drop_count(&counter), 0);
    rref.close();
    assert_eq!(
        drop_count(&counter),
        1,
        "ResourceRef::close runs T::drop immediately"
    );
    drop(r); // decrement Arc; count stays 1 (value already gone)
    assert_eq!(
        drop_count(&counter),
        1,
        "T::drop must not run a second time"
    );
}

#[test]
fn resource_ref_close_is_idempotent() {
    let (r, counter) = make_droppable();
    let rref1 = r.as_resource_ref();
    let rref2 = rref1.clone();
    rref1.close();
    assert_eq!(drop_count(&counter), 1);
    rref2.close(); // second close
    assert_eq!(
        drop_count(&counter),
        1,
        "second close must not re-run T::drop"
    );
    drop(r);
    assert_eq!(
        drop_count(&counter),
        1,
        "drop of Resource after close is also a no-op"
    );
}

#[test]
fn resource_ref_type_name_round_trips() {
    let r = Resource::new(PlainValue(0));
    let rref = r.as_resource_ref();
    // type_name() returns the std::any::type_name of PlainValue.
    // We only care it's non-empty and matches the resource's own type_name.
    assert_eq!(rref.type_name(), r.type_name());
    assert!(!rref.type_name().is_empty());
}

#[test]
fn resource_ref_type_mismatch_error_shape() {
    // type_mismatch_error was removed from ResourceRef at v0.4 P1 when
    // ResourceRef moved to dreamvm-term (which cannot depend on ResourceError
    // from dreamvm-resources). Construct the error directly; this tests the
    // same shape. The real BIF-level convenience helper will live in a
    // BIF-facing crate at B2 when typed-downcast BIFs land.
    let r = Resource::new(PlainValue(0));
    let rref = r.as_resource_ref();
    let err = ResourceError::TypeMismatch {
        expected: "SomeOtherType",
        actual: rref.type_name(),
    };
    match err {
        ResourceError::TypeMismatch { expected, actual } => {
            assert_eq!(expected, "SomeOtherType");
            assert_eq!(actual, rref.type_name());
        }
        _ => panic!("expected TypeMismatch"),
    }
}

// ---------------------------------------------------------------------------
// Concurrent safety
// ---------------------------------------------------------------------------

/// Test A: concurrent `close` from two threads -- idempotency.
///
/// Both threads each hold a clone and race to call `close`. `T::drop` must
/// run exactly once regardless of which thread wins the race.
#[test]
fn concurrent_close_drop_runs_exactly_once() {
    struct DroppableAtomic {
        drop_counter: Arc<AtomicUsize>,
    }
    impl Drop for DroppableAtomic {
        fn drop(&mut self) {
            self.drop_counter.fetch_add(1, Ordering::SeqCst);
        }
    }

    let drop_counter = Arc::new(AtomicUsize::new(0));
    let r1 = Resource::new(DroppableAtomic {
        drop_counter: Arc::clone(&drop_counter),
    });
    let r2 = r1.clone();

    let t1 = thread::spawn(move || r1.close());
    let t2 = thread::spawn(move || r2.close());
    t1.join().expect("thread 1 panicked");
    t2.join().expect("thread 2 panicked");

    assert_eq!(
        drop_counter.load(Ordering::SeqCst),
        1,
        "T::drop must run exactly once across concurrent closes"
    );
}

/// Test B: `with_value` while another thread calls `close` -- safe interleaving.
///
/// Thread 1 calls `with_value` in a loop until it observes `AlreadyClosed`.
/// The main thread sleeps briefly then closes the resource. The test asserts
/// that thread 1 eventually receives `AlreadyClosed` and that no deadlock or
/// double-drop occurs.
#[test]
fn with_value_safe_during_concurrent_close() {
    #[derive(Debug)]
    struct Observed {
        value: i32,
    }

    let r1 = Resource::new(Observed { value: 42 });
    let r2 = r1.clone();

    let reader = thread::spawn(move || {
        // Loop until AlreadyClosed is observed; yield to avoid busy-spin.
        loop {
            match r2.with_value(|t| t.value) {
                Ok(_) => thread::yield_now(),
                Err(ResourceError::AlreadyClosed) => break,
                Err(e) => panic!("unexpected error: {:?}", e),
            }
        }
    });

    thread::sleep(Duration::from_millis(1));
    r1.close();

    // Must complete without deadlock or panic.
    reader.join().expect("reader thread panicked");
}

/// Test C: Mutex-poisoning -- `is_closed` and `with_value` behaviour.
///
/// A thread panics inside `with_value`, poisoning the inner `Mutex`. After
/// the panic the impl treats poisoning as closed in `is_closed()`. `with_value`
/// recovers from the poisoned lock via `into_inner()` and still finds `Some(T)`,
/// so it returns `Ok` rather than `Err(AlreadyClosed)`.
///
/// This asymmetry between `is_closed()` and `with_value()` under poisoning is
/// a known design inconsistency documented in the scope doc Open questions
/// section ("Mutex poisoning is treated as closed"). This test pins the
/// current behaviour so any future fix is deliberate.
#[test]
fn poisoning_is_closed_true_with_value_recovers() {
    let r1 = Resource::new(PlainValue(7));
    let r2 = r1.clone();

    // Spawn a thread that panics inside `with_value`, poisoning the Mutex.
    let panicker = thread::spawn(move || {
        let _ = r1.with_value(|_| panic!("oops"));
    });
    // The thread panics; join returns Err. Do not propagate.
    let _ = panicker.join();

    // `is_closed()` treats a poisoned lock as closed (conservative / no double-drop).
    assert!(
        r2.is_closed(),
        "poisoned lock is treated as closed by is_closed()"
    );

    // `with_value` recovers from the poisoned lock via into_inner() and still
    // finds Some(T) -- it does NOT return AlreadyClosed. This is the current
    // documented behaviour; tracked for v0.5 multi-tenant hardening.
    let result = r2.with_value(|v| v.0);
    assert!(
        result.is_ok(),
        "with_value recovers from poisoned lock and finds Some(T): {:?}",
        result
    );
}

// ---------------------------------------------------------------------------
// ResourceError Display
// ---------------------------------------------------------------------------

#[test]
fn resource_error_already_closed_display() {
    let e = ResourceError::AlreadyClosed;
    let s = e.to_string();
    assert!(s.contains("closed"), "display should mention 'closed': {s}");
}

#[test]
fn resource_error_type_mismatch_display() {
    let e = ResourceError::TypeMismatch {
        expected: "FileHandle",
        actual: "SocketHandle",
    };
    let s = e.to_string();
    assert!(
        s.contains("FileHandle"),
        "display should mention expected type: {s}"
    );
    assert!(
        s.contains("SocketHandle"),
        "display should mention actual type: {s}"
    );
}
