use super::*;
use crate::{
    account::Account,
    scope::{host_scope, with_account},
    test_global::GLOBAL,
};
use allocator_api2::{boxed::Box as AllocBox, vec::Vec as AllocVec};
use std::{
    cell::RefCell,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

/// An inner allocator that counts what it hands out and can be told to refuse.
struct Observed {
    refuse: AtomicBool,
    allocated: AtomicUsize,
    released: AtomicUsize,
    resized: AtomicUsize,
}

impl Observed {
    fn new() -> Self {
        Self {
            refuse: AtomicBool::new(false),
            allocated: AtomicUsize::new(0),
            released: AtomicUsize::new(0),
            resized: AtomicUsize::new(0),
        }
    }

    fn balanced(&self) -> bool {
        self.allocated.load(Ordering::Relaxed) == self.released.load(Ordering::Relaxed)
    }
}

// SAFETY: forwards unchanged layouts and pointers to System, or returns null
// without handing out a block.
unsafe impl GlobalAlloc for Observed {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if self.refuse.load(Ordering::Relaxed) {
            return std::ptr::null_mut();
        }
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            self.allocated.fetch_add(layout.size(), Ordering::Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        self.released.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(pointer, layout) };
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        self.resized.fetch_add(1, Ordering::Relaxed);
        if self.refuse.load(Ordering::Relaxed) {
            return std::ptr::null_mut();
        }
        let replacement = unsafe { System.realloc(pointer, layout, new_size) };
        if !replacement.is_null() {
            self.allocated.fetch_add(new_size, Ordering::Relaxed);
            self.released.fetch_add(layout.size(), Ordering::Relaxed);
        }
        replacement
    }
}

fn filled(pointer: *mut u8, len: usize, byte: u8) -> bool {
    unsafe { std::slice::from_raw_parts(pointer, len) }
        .iter()
        .all(|value| *value == byte)
}

// --- the observing global allocator -------------------------------------

#[test]
fn layouts_zeroing_and_final_release_match_inner_requests() {
    let allocator = Allocator::from_allocator(Observed::new());
    let account = Account::new();
    for alignment in [1, 2, 8, 64, 4096] {
        for size in [1, 3, 31, 64, 257, 4097] {
            let layout = Layout::from_size_align(size, alignment).unwrap();
            let pointer = with_account(&account, || unsafe { allocator.alloc_zeroed(layout) });
            assert!(!pointer.is_null());
            assert_eq!(pointer.addr() % alignment, 0);
            assert!(filled(pointer, size, 0));
            assert_eq!(account.live_bytes(), size);
            unsafe { allocator.dealloc(pointer, layout) };
            assert_eq!(account.live_bytes(), 0);
        }
    }
    assert!(allocator.inner.balanced());
}

#[test]
fn host_block_stays_host_when_resized_inside_a_scope() {
    let allocator = Allocator::from_allocator(Observed::new());
    let layout = Layout::from_size_align(37, 64).unwrap();
    let pointer = host_scope(|| unsafe { allocator.alloc(layout) });
    assert!(!pointer.is_null());
    unsafe { pointer.write_bytes(0x5a, layout.size()) };
    let account = Account::new();

    allocator.inner.refuse.store(true, Ordering::Relaxed);
    let refused = with_account(&account, || unsafe {
        allocator.realloc(pointer, layout, 97)
    });
    assert!(refused.is_null());
    assert!(filled(pointer, layout.size(), 0x5a));
    allocator.inner.refuse.store(false, Ordering::Relaxed);

    let resized = with_account(&account, || unsafe {
        allocator.realloc(pointer, layout, 97)
    });
    assert!(!resized.is_null());
    assert_eq!(
        allocator.inner.resized.load(Ordering::Relaxed),
        2,
        "the backend resized it"
    );
    assert_eq!(resized.addr() % layout.align(), 0);
    assert_eq!(account.live_bytes(), 0);
    assert!(filled(resized, layout.size(), 0x5a));
    unsafe { allocator.dealloc(resized, Layout::from_size_align(97, 64).unwrap()) };
    assert!(allocator.inner.balanced());
}

#[test]
fn tracked_block_stays_charged_to_its_account_when_resized_elsewhere() {
    let allocator = Allocator::from_allocator(Observed::new());
    let account = Account::new();
    let layout = Layout::from_size_align(37, 64).unwrap();
    let pointer = with_account(&account, || unsafe { allocator.alloc(layout) });
    assert!(!pointer.is_null());
    unsafe { pointer.write_bytes(0x5a, layout.size()) };

    let foreign = Account::new();
    let grown = with_account(&foreign, || unsafe {
        allocator.realloc(pointer, layout, 97)
    });
    assert!(!grown.is_null());
    assert_eq!(account.live_bytes(), 97);
    assert_eq!(foreign.live_bytes(), 0);
    assert!(filled(grown, layout.size(), 0x5a));

    let grown_layout = Layout::from_size_align(97, 64).unwrap();
    unsafe { grown.write_bytes(0x6c, grown_layout.size()) };
    let shrunk = with_account(&foreign, || unsafe {
        allocator.realloc(grown, grown_layout, 13)
    });
    assert!(!shrunk.is_null());
    assert_eq!(account.live_bytes(), 13);
    assert_eq!(foreign.live_bytes(), 0);
    assert!(filled(shrunk, 13, 0x6c));

    unsafe { allocator.dealloc(shrunk, Layout::from_size_align(13, 64).unwrap()) };
    assert_eq!(account.live_bytes(), 0);
    assert!(allocator.inner.balanced());
}

#[test]
fn refused_allocations_and_resizes_leave_everything_as_it_was() {
    let allocator = Allocator::from_allocator(Observed::new());
    let account = Account::new();
    let layout = Layout::from_size_align(37, 64).unwrap();

    allocator.inner.refuse.store(true, Ordering::Relaxed);
    assert!(with_account(&account, || unsafe { allocator.alloc(layout) }).is_null());
    assert_eq!(account.live_bytes(), 0);
    allocator.inner.refuse.store(false, Ordering::Relaxed);

    let pointer = with_account(&account, || unsafe { allocator.alloc(layout) });
    assert!(!pointer.is_null());
    unsafe { pointer.write_bytes(0x5a, layout.size()) };
    // The backend refuses the replacement.
    allocator.inner.refuse.store(true, Ordering::Relaxed);
    assert!(unsafe { allocator.realloc(pointer, layout, 97) }.is_null());
    allocator.inner.refuse.store(false, Ordering::Relaxed);
    assert_eq!(account.live_bytes(), 37);
    assert!(filled(pointer, layout.size(), 0x5a));

    unsafe { allocator.dealloc(pointer, layout) };
    assert_eq!(account.live_bytes(), 0);
    assert!(allocator.inner.balanced());
}

#[test]
fn index_refusal_frees_the_new_block() {
    let allocator = Allocator::from_allocator(Observed::new());
    let account = Account::new();
    let layout = Layout::from_size_align(37, 64).unwrap();

    slim::refuse_next_reservation();
    assert!(with_account(&account, || unsafe { allocator.alloc(layout) }).is_null());
    assert_eq!(account.live_bytes(), 0);
    assert!(allocator.inner.balanced(), "the refused block was freed");
}

#[test]
fn refused_resize_keeps_its_charge_even_when_the_index_cannot_grow() {
    let allocator = Allocator::from_allocator(Observed::new());
    let account = Account::new();
    let layout = Layout::from_size_align(37, 64).unwrap();
    let pointer = with_account(&account, || unsafe { allocator.alloc(layout) });
    assert!(!pointer.is_null());

    allocator.inner.refuse.store(true, Ordering::Relaxed);
    // A refused resize keeps the existing entry without reserving space.
    slim::refuse_next_reservation();
    assert!(unsafe { allocator.realloc(pointer, layout, 97) }.is_null());
    allocator.inner.refuse.store(false, Ordering::Relaxed);
    assert_eq!(
        account.live_bytes(),
        37,
        "the unchanged block is still charged"
    );

    // A backend-refused resize never reaches `admit`, so the injected fault
    // is still armed. The next admission consumes it: the charge stays at
    // 37 because the block it obtained was freed without being handed out.
    assert!(with_account(&account, || unsafe { allocator.alloc(layout) }).is_null());
    assert_eq!(
        account.live_bytes(),
        37,
        "the refused admission left no charge"
    );

    unsafe { allocator.dealloc(pointer, layout) };
    assert_eq!(account.live_bytes(), 0);
    assert!(allocator.inner.balanced());
}

#[test]
fn shared_value_stays_charged_to_its_creator_across_threads_and_arc_drops() {
    // The creator account stays leased for the whole test: a retired slot
    // returns to the pool the moment its last block is freed, and these
    // reads by slot id must not race another test's new lease.
    let account = Account::new();
    let slot = account.slot();
    let backing = with_account(&account, || Arc::new([7_u8; 37]));
    let charged = account.live_bytes();
    assert!(charged > 37);

    let other = Account::new();
    let imported = with_account(&other, || Arc::clone(&backing));
    assert_eq!(account.live_bytes(), charged);
    assert_eq!(other.live_bytes(), 0);

    drop(backing);
    assert_eq!(
        account::live_bytes(slot),
        charged,
        "the importer's reference keeps it alive and charged"
    );
    std::thread::spawn(move || drop(imported)).join().unwrap();
    assert_eq!(account::live_bytes(slot), 0, "freed on another thread");
}

#[test]
fn nested_scopes_restore_on_return_and_unwind() {
    let outer = Account::new();
    let inner = Account::new();
    with_account(&outer, || {
        let value = with_account(&inner, || Arc::new(7_u64));
        assert!(inner.live_bytes() > 0);
        drop(value);
        assert_eq!(inner.live_bytes(), 0);
        let _ = std::panic::catch_unwind(|| with_account(&inner, || panic!("scope unwind")));
        let restored = scope::current_account().expect("outer scope is still entered");
        assert!(restored.is(&outer));
    });
    assert!(scope::current_account().is_none());
}

thread_local! { static LAST: RefCell<Option<Arc<[u8; 37]>>> = const { RefCell::new(None) }; }

#[test]
fn thread_local_value_is_released_at_thread_exit() {
    let account = Account::new();
    let worker_account = account.clone();
    let charged = std::thread::spawn(move || {
        // Touch LAST first so the scope cell, created later, is destroyed
        // before LAST releases its value.
        LAST.with(|slot| assert!(slot.borrow().is_none()));
        with_account(&worker_account, || {
            LAST.with(|slot| *slot.borrow_mut() = Some(Arc::new([3_u8; 37])));
        });
        worker_account.live_bytes()
    })
    .join()
    .unwrap();
    assert!(charged > 37, "the value was charged while the thread ran");
    assert_eq!(account.live_bytes(), 0);
}

/// Enters a scope from a thread-local destructor that runs after the scope
/// cell has been destroyed.
struct EntersScopeOnDrop;

impl Drop for EntersScopeOnDrop {
    fn drop(&mut self) {
        let account = Account::new();
        with_account(&account, || drop(std::hint::black_box(Box::new([1_u8; 8]))));
    }
}

thread_local! { static ENTERS_LATE: EntersScopeOnDrop = const { EntersScopeOnDrop }; }

#[test]
fn entering_a_scope_during_thread_teardown_does_not_panic() {
    std::thread::spawn(|| {
        // Register ENTERS_LATE before the scope cell, so the cell's destructor
        // runs first.
        ENTERS_LATE.with(|_| {});
        host_scope(|| {});
    })
    .join()
    .expect("a scope entered after teardown is ignored, not a panic");
}

// --- allocator handles ---------------------------------------------------

static NOT_INSTALLED: Allocator<System> = Allocator::system();

#[test]
fn only_the_installed_instance_can_be_confirmed() {
    // OBSERVED is already set here, so the negative control fails the
    // identity check. The first-observation evidence path, with no published
    // singleton, is covered by tests/origin_allocator_uninstalled.rs.
    GLOBAL.observe_global().unwrap();
    GLOBAL.observe_global().expect("confirming again succeeds");
    assert!(matches!(
        NOT_INSTALLED.observe_global(),
        Err(crate::AccountingError::GlobalObservationUnavailable)
    ));
}

#[test]
fn raw_override_hides_the_surrounding_owned_context_and_allocator() {
    let observation = GLOBAL.observe_global().unwrap();
    let vm = crate::VmAccounting::new();
    vm.certify_complete_contexts(observation);
    let context = vm.context(crate::AllocationCategory::Processes);
    let raw = Account::new();
    let (captured_context, handle) = context.with_scope(|| {
        let guard = crate::enter_origin_slot(raw.slot());
        let captured_context = crate::capture_context();
        let handle = capture_allocator();
        let ordinary = std::hint::black_box(Box::new([0_u8; 17]));
        assert_eq!(raw.live_bytes(), 17);
        drop(ordinary);
        drop(guard);
        assert!(crate::capture_context().is_some());
        (captured_context, handle)
    });
    let value = AllocBox::new_in([0_u8; 23], handle);
    assert_eq!(vm.snapshot().unwrap().total, 0);
    assert_eq!(raw.live_bytes(), 0);
    assert!(captured_context.is_none());
    drop(value);
}

#[test]
fn confirmed_handle_charges_directly_through_resizes_and_conversion() {
    GLOBAL.observe_global().unwrap();
    let account = Account::new();
    let allocator = with_account(&account, capture_allocator);
    let mut values = AllocVec::new_in(allocator);
    values.try_reserve_exact(32).unwrap();
    values.extend(0_u64..17);
    assert_eq!(account.live_bytes(), 32 * size_of::<u64>());
    assert!(
        !GLOBAL.slim.tracks(values.as_ptr().addr()),
        "direct blocks have no index entry"
    );
    let boxed = values.into_boxed_slice();
    assert_eq!(
        account.live_bytes(),
        17 * size_of::<u64>(),
        "shrinking released the excess"
    );

    let other = Account::new();
    with_account(&other, || drop(boxed));
    assert_eq!(account.live_bytes(), 0);
    assert_eq!(other.live_bytes(), 0);
}

#[test]
fn handle_blocks_are_released_on_other_threads_and_at_thread_exit() {
    GLOBAL.observe_global().unwrap();
    let account = Account::new();
    let allocator = with_account(&account, capture_allocator);
    let boxed = AllocBox::new_in([7_u8; 31], allocator);
    assert_eq!(account.live_bytes(), 31);
    std::thread::spawn(move || drop(boxed)).join().unwrap();
    assert_eq!(account.live_bytes(), 0);

    thread_local! {
        static HELD: RefCell<Option<AllocVec<u8, OriginAllocator>>> = const { RefCell::new(None) };
    }
    let worker_account = account.clone();
    let charged = std::thread::spawn(move || {
        // Touch HELD first so the scope cell is destroyed before HELD.
        HELD.with(|held| assert!(held.borrow().is_none()));
        let allocator = with_account(&worker_account, capture_allocator);
        let mut value = AllocVec::new_in(allocator);
        value.try_reserve_exact(41).unwrap();
        value.push(9);
        HELD.with(|held| *held.borrow_mut() = Some(value));
        worker_account.live_bytes()
    })
    .join()
    .unwrap();
    assert_eq!(charged, 41);
    assert_eq!(account.live_bytes(), 0);
}

#[test]
fn handle_layouts_zeroing_and_resizes_charge_exact_sizes() {
    GLOBAL.observe_global().unwrap();
    let account = Account::new();
    let allocator = with_account(&account, capture_allocator);
    for size in [0, 1, 7, 257] {
        for alignment in [1, 8, 64] {
            let layout = Layout::from_size_align(size, alignment).unwrap();
            let block = allocator.allocate_zeroed(layout).unwrap();
            assert_eq!(block.len(), size);
            assert_eq!(block.cast::<u8>().as_ptr().addr() % alignment, 0);
            assert_eq!(account.live_bytes(), size);
            let start = block.cast::<u8>().as_ptr();
            assert!(filled(start, size, 0));
            unsafe { start.write_bytes(0x5a, size) };

            let grown_layout = Layout::from_size_align(size + 19, alignment * 2).unwrap();
            let grown =
                unsafe { allocator.grow_zeroed(block.cast(), layout, grown_layout) }.unwrap();
            assert_eq!(grown.len(), size + 19);
            assert_eq!(grown.cast::<u8>().as_ptr().addr() % (alignment * 2), 0);
            let grown_start = grown.cast::<u8>().as_ptr();
            assert!(filled(grown_start, size, 0x5a));
            assert!(filled(unsafe { grown_start.add(size) }, 19, 0));
            assert_eq!(account.live_bytes(), size + 19);

            let shrunk_layout = Layout::from_size_align(size.min(3), alignment).unwrap();
            let shrunk =
                unsafe { allocator.shrink(grown.cast(), grown_layout, shrunk_layout) }.unwrap();
            assert_eq!(shrunk.len(), size.min(3));
            assert_eq!(account.live_bytes(), size.min(3));
            assert!(filled(shrunk.cast::<u8>().as_ptr(), shrunk.len(), 0x5a));
            unsafe { allocator.deallocate(shrunk.cast(), shrunk_layout) };
            assert_eq!(account.live_bytes(), 0);
        }
    }
}

#[test]
fn handle_backend_resizes_keep_bytes_zero_the_tail_and_charge_the_difference() {
    GLOBAL.observe_global().unwrap();
    let account = Account::new();
    let allocator = with_account(&account, capture_allocator);
    let small = Layout::from_size_align(24, 8).unwrap();
    let large = Layout::from_size_align(4096, 8).unwrap();

    let block = allocator.allocate(small).unwrap();
    let start = block.cast::<u8>().as_ptr();
    unsafe { start.write_bytes(0x5a, small.size()) };
    let grown = unsafe { allocator.grow_zeroed(block.cast(), small, large) }.unwrap();
    let grown_start = grown.cast::<u8>().as_ptr();
    assert!(filled(grown_start, small.size(), 0x5a));
    assert!(filled(
        unsafe { grown_start.add(small.size()) },
        large.size() - small.size(),
        0
    ));
    assert_eq!(account.live_bytes(), large.size());

    let shrunk = unsafe { allocator.shrink(grown.cast(), large, small) }.unwrap();
    assert!(filled(shrunk.cast::<u8>().as_ptr(), small.size(), 0x5a));
    assert_eq!(account.live_bytes(), small.size());

    let regrown = unsafe { allocator.grow(shrunk.cast(), small, large) }.unwrap();
    assert!(filled(regrown.cast::<u8>().as_ptr(), small.size(), 0x5a));
    assert_eq!(account.live_bytes(), large.size());
    unsafe { allocator.deallocate(regrown.cast(), large) };
    assert_eq!(account.live_bytes(), 0);
}

#[test]
fn handle_blocks_are_released_to_the_origin_on_another_thread() {
    GLOBAL.observe_global().unwrap();
    let account = Account::new();
    let slot = account.slot();
    let allocator = with_account(&account, capture_allocator);
    let value = AllocBox::new_in([3_u8; 29], allocator);
    assert_eq!(account::live_bytes(slot), 29);
    // The account stays leased here: a retired slot may be handed to another
    // test the moment its last block is freed.
    std::thread::spawn(move || drop(value)).join().unwrap();
    assert_eq!(account.live_bytes(), 0);
}

#[test]
fn unconfirmed_handle_allocates_like_the_global_allocator() {
    let account = Account::new();
    let allocator = OriginAllocator {
        direct: false,
        account: Some(account.clone()),
        test_provider: None,
    };
    let mut values: AllocVec<u8, _> = AllocVec::new_in(allocator);
    values.try_reserve_exact(8).unwrap();
    assert_eq!(
        account.live_bytes(),
        0,
        "an unconfirmed handle does not charge its account"
    );
    drop(values);

    let ambient = Account::new();
    let values = with_account(&ambient, || {
        let mut values: AllocVec<u8, _> = AllocVec::new_in(OriginAllocator {
            direct: false,
            account: Some(account.clone()),
            test_provider: None,
        });
        values.try_reserve_exact(8).unwrap();
        values
    });
    assert_eq!(
        ambient.live_bytes(),
        8,
        "it is charged like any global allocation"
    );
    drop(values);
    assert_eq!(ambient.live_bytes(), 0);
}

/// A backend for a direct provider that can be told to refuse.
struct Refusing {
    refuse: AtomicBool,
}

// SAFETY: forwards unchanged to System, or returns null without allocating.
unsafe impl GlobalAlloc for Refusing {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if self.refuse.load(Ordering::Relaxed) {
            std::ptr::null_mut()
        } else {
            unsafe { System.alloc(layout) }
        }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
    }
}

static REFUSING: Allocator<Refusing> = Allocator::from_allocator(Refusing {
    refuse: AtomicBool::new(false),
});

#[test]
fn refused_handle_growth_keeps_the_block_and_its_charge() {
    let account = Account::new();
    let allocator = OriginAllocator {
        direct: true,
        account: Some(account.clone()),
        test_provider: Some(&REFUSING),
    };
    let mut values = AllocVec::new_in(allocator);
    values.try_reserve_exact(8).unwrap();
    values.extend_from_slice(&[1_u8, 2, 3, 4, 5, 6, 7, 8]);
    let pointer = values.as_ptr();

    REFUSING.inner.refuse.store(true, Ordering::Relaxed);
    assert!(values.try_reserve_exact(8).is_err());
    REFUSING.inner.refuse.store(false, Ordering::Relaxed);
    assert_eq!(values.as_ptr(), pointer);
    assert_eq!(values.as_slice(), &[1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(account.live_bytes(), 8);

    values.try_reserve_exact(8).unwrap();
    assert_eq!(account.live_bytes(), values.capacity());
    drop(values);
    assert_eq!(account.live_bytes(), 0);
}
