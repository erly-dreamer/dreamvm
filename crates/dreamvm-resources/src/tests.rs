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
    let resource = Resource::new_unregistered(Droppable {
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
    let r = Resource::new_unregistered(PlainValue(42));
    assert_eq!(r.strong_count(), 1);
}

#[test]
fn new_resource_is_not_closed() {
    let r = Resource::new_unregistered(PlainValue(1));
    assert!(!r.is_closed());
}

// ---------------------------------------------------------------------------
// Clone
// ---------------------------------------------------------------------------

#[test]
fn clone_increments_strong_count() {
    let r1 = Resource::new_unregistered(PlainValue(7));
    let r2 = r1.clone();
    assert_eq!(r1.strong_count(), 2);
    assert_eq!(r2.strong_count(), 2);
}

#[test]
fn dropping_clone_decrements_strong_count() {
    let r1 = Resource::new_unregistered(PlainValue(7));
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
    let r = Resource::new_unregistered(PlainValue(99));
    let result = r.with_value(|v| v.0);
    assert_eq!(result, Ok(99));
}

#[test]
fn with_value_sees_same_data_across_clones() {
    let r1 = Resource::new_unregistered(PlainValue(123));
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
    let r1 = Resource::new_unregistered(PlainValue(0));
    let r2 = r1.clone(); // keep another clone to observe state
    r1.close();
    assert!(r1.is_closed(), "the closing handle remains a tombstone");
    assert_eq!(
        r1.with_value(|value| value.0),
        Err(ResourceError::AlreadyClosed),
        "the closing handle remains available for fallible access"
    );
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
    let r1 = Resource::new_unregistered(PlainValue(5));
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
    let r = Resource::new_unregistered(PlainValue(3));
    assert_eq!(r.strong_count(), 1);
    let rref = r.as_resource_ref();
    assert_eq!(r.strong_count(), 2);
    assert_eq!(rref.strong_count(), 2);
}

#[test]
fn resource_ref_is_closed_reflects_resource_state() {
    let r = Resource::new_unregistered(PlainValue(0));
    let rref = r.as_resource_ref();
    assert!(!rref.is_closed());
    r.close();
    assert!(rref.is_closed());
}

#[test]
fn resource_ref_close_marks_resource_closed() {
    let r = Resource::new_unregistered(PlainValue(0));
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
    let r = Resource::new_unregistered(PlainValue(0));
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
    let r = Resource::new_unregistered(PlainValue(0));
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
    let r1 = Resource::new_unregistered(DroppableAtomic {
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

    let r1 = Resource::new_unregistered(Observed { value: 42 });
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
/// A thread panics inside `with_value`, poisoning the inner `Mutex`. NIF-3 (P3)
/// makes a poisoned resource behave as a dead resource: `is_closed()` reports it
/// closed AND `with_value` refuses access with `ResourceError::Poisoned` rather
/// than recovering possibly-torn state via `into_inner()`. This test pins the
/// P3 contract (it previously pinned the old silent-recovery behaviour, tracked
/// as a design inconsistency in the scope doc's Open questions -- now resolved).
#[test]
fn poisoning_is_closed_true_with_value_returns_poisoned() {
    let r1 = Resource::new_unregistered(PlainValue(7));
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

    // P3: `with_value` refuses a poisoned resource with `Poisoned` -- it never
    // hands back the possibly-torn value.
    assert_eq!(
        r2.with_value(|v| v.0).unwrap_err(),
        ResourceError::Poisoned,
        "with_value on a poisoned resource returns Poisoned"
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

// ---------------------------------------------------------------------------
// Native panic contract: P7 (caught panicking Drop), P4 (truncated
// {rust_panic, Msg}), P6 (caught-dispatch guard)
// ---------------------------------------------------------------------------

/// A resource whose `Drop` panics. Models a native destructor (a NIF's release
/// callback, a socket teardown) that blows up: it must never unwind into the GC
/// collector or the explicit-close call site.
struct PanicOnDrop {
    /// Set to `true` the instant `Drop` begins, so the test can prove the
    /// destructor actually ran (and was contained) rather than being skipped.
    dropped: Arc<AtomicUsize>,
}

impl Drop for PanicOnDrop {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::SeqCst);
        panic!("PanicOnDrop::drop blew up");
    }
}

/// P7: a panicking `T::drop` on the explicit-close path (`force_close`) is
/// caught -- `close()` returns normally, the destructor ran once, and the VM
/// survives (reaching the assertions below proves no unwind escaped).
#[test]
fn panicking_drop_is_caught_on_explicit_close() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let r = Resource::new_unregistered(PanicOnDrop {
        dropped: Arc::clone(&dropped),
    });

    // Pre-fix (no catch_unwind in drop_caught) this unwinds through `close`.
    r.close();

    assert_eq!(
        dropped.load(Ordering::SeqCst),
        1,
        "the panicking destructor must have run exactly once, contained"
    );
}

/// P7: a panicking `T::drop` on the natural (last-`Arc`-gone) collection path is
/// caught in `ResourceInner::drop` -- `drop(r)` returns normally.
#[test]
fn panicking_drop_is_caught_on_natural_drop() {
    let dropped = Arc::new(AtomicUsize::new(0));
    let r = Resource::new_unregistered(PanicOnDrop {
        dropped: Arc::clone(&dropped),
    });

    // Dropping the last handle collects the inner; the panicking destructor
    // must not unwind through `Arc`'s drop glue.
    drop(r);

    assert_eq!(
        dropped.load(Ordering::SeqCst),
        1,
        "the panicking destructor runs exactly once on the natural drop path"
    );
}

/// P4: `rust_panic_reason` builds `{rust_panic, Msg}` with `Msg` a binary, and a
/// message longer than the cap is truncated to <= `MAX_PANIC_MSG_BYTES` bytes.
#[test]
fn rust_panic_reason_is_tuple_with_bounded_binary() {
    use crate::{MAX_PANIC_MSG_BYTES, rust_panic_reason};
    use dreamvm_term::ReprView;

    let long = "boom ".repeat(200); // 1000 bytes, well over the 256-byte cap
    let reason = rust_panic_reason(&long);

    let elems = match reason.view() {
        ReprView::Tuple(es) => es.to_vec(),
        other => panic!("reason must be a 2-tuple; got {other:?}"),
    };
    assert_eq!(elems.len(), 2, "reason is {{rust_panic, Msg}}");
    assert!(
        matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "rust_panic"),
        "first element is the rust_panic atom, got {:?}",
        elems[0]
    );
    match elems[1].view() {
        ReprView::Binary(b) => {
            assert!(
                b.len() <= MAX_PANIC_MSG_BYTES,
                "the message binary is hard-capped at {MAX_PANIC_MSG_BYTES} bytes, got {}",
                b.len()
            );
            assert!(
                long.as_bytes().starts_with(b),
                "the truncated message is a prefix of the original"
            );
        }
        other => panic!("Msg must be a binary; got {other:?}"),
    }
}

/// P4: a message that already fits passes through unchanged, and truncation
/// never splits a multi-byte UTF-8 codepoint.
#[test]
fn truncate_panic_message_fits_and_respects_char_boundaries() {
    use crate::{MAX_PANIC_MSG_BYTES, truncate_panic_message};

    assert_eq!(
        truncate_panic_message("short"),
        "short",
        "a message under the cap is returned unchanged"
    );

    // A string of 3-byte codepoints ('あ' = 3 bytes). 100 * 3 = 300 bytes > cap;
    // 256 is not a multiple of 3, so a naive byte cut would split a codepoint.
    let wide = "あ".repeat(100);
    let truncated = truncate_panic_message(&wide);
    assert!(
        truncated.len() <= MAX_PANIC_MSG_BYTES,
        "truncated length is within the cap"
    );
    // If it split a codepoint this slice would not be valid UTF-8 and the call
    // above would already have panicked; assert the boundary explicitly too.
    assert!(
        wide.is_char_boundary(truncated.len()),
        "truncation lands on a char boundary"
    );
    assert!(
        truncated.len().is_multiple_of(3),
        "only whole 3-byte codepoints kept"
    );
}

/// P6: the caught-dispatch guard is observable as `true` at the moment a panic
/// is thrown inside a `catch_unwind` it wraps (this is exactly what the daemon
/// panic hook reads, on the panicking thread, before the stack unwinds), and it
/// self-heals to `false` after the guarded region unwinds.
#[test]
fn caught_dispatch_guard_is_set_at_panic_time_and_self_heals() {
    use crate::{CaughtDispatch, in_caught_dispatch};
    use std::panic::{AssertUnwindSafe, catch_unwind};

    assert!(!in_caught_dispatch(), "no guard active at the start");

    let observed_at_panic = Arc::new(AtomicUsize::new(0));
    let obs = Arc::clone(&observed_at_panic);

    let result = {
        // The guard is held across the catch_unwind, mirroring the drive site.
        let _guard = CaughtDispatch::new();
        assert!(in_caught_dispatch(), "guard sets the flag while held");
        catch_unwind(AssertUnwindSafe(|| {
            // Record what the panic hook would see, then panic. A real hook runs
            // right here (before unwinding) and must observe `true`.
            obs.store(usize::from(in_caught_dispatch()), Ordering::SeqCst);
            panic!("isolated dispatch panic");
        }))
    };

    assert!(result.is_err(), "the panic was caught, not propagated");
    assert_eq!(
        observed_at_panic.load(Ordering::SeqCst),
        1,
        "the flag reads `true` at panic time -- the hook would stay quiet (P6)"
    );
    assert!(
        !in_caught_dispatch(),
        "the guard clears the flag even though the region unwound (self-healing)"
    );
}

/// P6: nested guards keep the flag set until the outermost drops (depth
/// counting, not a bare bool).
#[test]
fn caught_dispatch_guards_nest() {
    use crate::{CaughtDispatch, in_caught_dispatch};

    let outer = CaughtDispatch::new();
    {
        let inner = CaughtDispatch::new();
        assert!(in_caught_dispatch());
        drop(inner);
        assert!(in_caught_dispatch(), "outer guard still holds the flag");
    }
    drop(outer);
    assert!(
        !in_caught_dispatch(),
        "flag clears only when the last guard drops"
    );
}
