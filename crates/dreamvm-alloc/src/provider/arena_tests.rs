//! The jemalloc provider against its own oracle: every live block sits in a
//! chunk owned by the origin it is charged to.

use super::{arena, placement::CHUNK};
use crate::{AllocationCategory, VmAccounting, account, capture_allocator, test_global::GLOBAL};
use allocator_api2::vec::Vec as AllocVec;
use std::{
    alloc::{GlobalAlloc, Layout},
    sync::{Arc, Barrier, Mutex},
};

fn run_child(case: &str, test: &str, malloc_conf: &str) {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env("DREAMVM_ALLOC_TEST_CHILD", case)
        .env("_RJEM_MALLOC_CONF", malloc_conf)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // A hung child must not wedge the parent's wait. The bound stays below
    // nextest's 180-second cap so the child is killed, and its transcript
    // reported, before the runner terminates the test.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let status = loop {
        match child.try_wait().expect("child status is readable") {
            Some(status) => break status,
            None if std::time::Instant::now() >= deadline => {
                child.kill().expect("the child is still running");
                break child.wait().expect("the killed child exits");
            }
            None => std::thread::sleep(std::time::Duration::from_millis(10)),
        }
    };
    let output = child
        .wait_with_output()
        .expect("child output is collectable");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        status.success() && stdout.contains("allocator child finished"),
        "allocator child exited with {}\n{stdout}\n{stderr}",
        status
    );
}

fn is_child(case: &str) -> bool {
    std::env::var_os("DREAMVM_ALLOC_TEST_CHILD").as_deref() == Some(case.as_ref())
}

fn certified() -> VmAccounting {
    let observation = GLOBAL.observe_global().unwrap();
    let accounting = VmAccounting::try_new().expect("origins available");
    accounting.certify_complete_contexts(observation);
    accounting
}

/// A tracked allocation and the origin it was made for.
struct Block {
    pointer: *mut u8,
    layout: Layout,
    slot: u16,
    /// The chunk owner it must sit in: its slot when allocated on a thread
    /// with explicit caches, 0 (the default arena, indexed) otherwise.
    placed: u16,
}

// SAFETY: a raw block moved between test threads that free it exactly once.
unsafe impl Send for Block {}

fn rng(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn allocate(vm: &VmAccounting, category: AllocationCategory, state: &mut u64) -> Block {
    let r = rng(state);
    let size = if r.is_multiple_of(8) {
        1 + (r >> 8) as usize % (1 << 20)
    } else {
        8 + (r >> 8) as usize % 4096
    };
    let align = [1, 8, 16, 64, 4096][(r >> 40) as usize % 5];
    let layout = Layout::from_size_align(size, align).unwrap();
    let context = vm.context(category);
    let slot = context.account().slot();
    let pointer = context.with_scope(|| unsafe {
        if r & 1 == 0 {
            GLOBAL.alloc(layout)
        } else {
            GLOBAL.alloc_zeroed(layout)
        }
    });
    assert!(!pointer.is_null());
    assert_eq!(pointer.addr() % align, 0);
    let placed = if arena::thread_has_caches() { slot } else { 0 };
    assert_eq!(
        arena::origin_of(pointer.addr()),
        placed,
        "a block lives in its origin's chunk on a cached thread, else in the default arena"
    );
    Block {
        pointer,
        layout,
        slot,
        placed,
    }
}

fn grow(block: Block, state: &mut u64) -> Block {
    let new_size = if rng(state) & 1 == 0 {
        block.layout.size() * 2 + 1
    } else {
        (block.layout.size() / 2).max(1)
    };
    let payload = [0xa5; 16];
    let prefix = payload.len().min(block.layout.size()).min(new_size);
    // SAFETY: the block is exclusively owned and the prefix fits both layouts.
    unsafe {
        block
            .pointer
            .copy_from_nonoverlapping(payload.as_ptr(), prefix)
    };
    // Resized with no scope at all: the block stays charged to its origin.
    let pointer = unsafe { GLOBAL.realloc(block.pointer, block.layout, new_size) };
    assert!(!pointer.is_null());
    assert_eq!(pointer.addr() % block.layout.align(), 0);
    // SAFETY: the successful resize preserves the initialized prefix.
    assert_eq!(
        unsafe { std::slice::from_raw_parts(pointer, prefix) },
        &payload[..prefix]
    );
    assert_eq!(arena::origin_of(pointer.addr()), block.placed);
    Block {
        pointer,
        layout: Layout::from_size_align(new_size, block.layout.align()).unwrap(),
        slot: block.slot,
        placed: block.placed,
    }
}

fn release(block: Block) {
    assert_eq!(arena::origin_of(block.pointer.addr()), block.placed);
    unsafe { GLOBAL.dealloc(block.pointer, block.layout) };
}

#[test]
fn caches_require_observation_of_the_installed_wrapper() {
    const CASE: &str = "require-observation";
    if !is_child(CASE) {
        run_child(
            CASE,
            "provider::arena_tests::caches_require_observation_of_the_installed_wrapper",
            "",
        );
        return;
    }
    static NOT_INSTALLED: crate::Allocator<tikv_jemallocator::Jemalloc> =
        crate::Allocator::from_allocator(tikv_jemallocator::Jemalloc);

    crate::use_thread_caches();
    assert!(!arena::thread_has_caches());
    assert!(matches!(
        NOT_INSTALLED.observe_global(),
        Err(crate::AccountingError::GlobalObservationUnavailable)
    ));
    GLOBAL.observe_global().unwrap();
    crate::use_thread_caches();
    assert!(arena::thread_has_caches());
    println!("allocator child finished");
}

#[test]
fn cached_shrink_below_alignment_preserves_alignment_and_bytes() {
    GLOBAL.observe_global().unwrap();
    let account = account::Account::new();
    crate::use_thread_caches();
    assert!(arena::thread_has_caches());
    let old = Layout::from_size_align(64, 16).unwrap();
    let new = Layout::from_size_align(8, 16).unwrap();
    let mut blocks = [std::ptr::null_mut(); 16];
    for block in &mut blocks {
        let pointer = crate::scope::with_account(&account, || unsafe { GLOBAL.alloc_zeroed(old) });
        assert!(!pointer.is_null());
        assert_eq!(arena::origin_of(pointer.addr()), account.slot());
        // SAFETY: the allocation is live, zero-initialized, and exclusively owned.
        let bytes = unsafe { std::slice::from_raw_parts_mut(pointer, old.size()) };
        assert_eq!(bytes, &[0; 64]);
        bytes[..8].copy_from_slice(b"preserve");

        // SAFETY: the original layout and a nonzero new size with the same alignment.
        *block = unsafe { GLOBAL.realloc(pointer, old, new.size()) };
        assert!(!block.is_null());
        assert_eq!(block.addr() % new.align(), 0);
        // SAFETY: the successful shrink retains the initialized eight-byte prefix.
        assert_eq!(
            unsafe { std::slice::from_raw_parts(*block, new.size()) },
            b"preserve"
        );
    }
    for block in blocks {
        // SAFETY: all blocks are live and have the resized layout.
        unsafe { GLOBAL.dealloc(block, new) };
    }
    assert_eq!(account.live_bytes(), 0);
}

#[test]
fn placement_oracle_holds_across_threads_vms_resizes_and_cross_thread_frees() {
    const THREADS: usize = 4;
    const CATEGORIES: [AllocationCategory; 3] = [
        AllocationCategory::Processes,
        AllocationCategory::Binary,
        AllocationCategory::Ets,
    ];
    let vms: Arc<Vec<VmAccounting>> = Arc::new((0..3).map(|_| certified()).collect());
    let slots: Vec<u16> = vms
        .iter()
        .flat_map(|vm| CATEGORIES.map(|category| vm.context(category).account().slot()))
        .collect();
    let before: Vec<usize> = slots
        .iter()
        .map(|slot| account::live_bytes(*slot))
        .collect();
    let start = Arc::new(Barrier::new(THREADS));
    let pool: Arc<Vec<Mutex<Option<Block>>>> =
        Arc::new((0..512).map(|_| Mutex::new(None)).collect());
    let workers: Vec<_> = (0..THREADS)
        .map(|index| {
            let (vms, start, pool) = (Arc::clone(&vms), Arc::clone(&start), Arc::clone(&pool));
            std::thread::spawn(move || {
                // Half the threads are schedulers with explicit tcaches, half
                // are not; both must attribute exactly.
                if index % 2 == 0 {
                    crate::use_thread_caches();
                }
                let mut state = 0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(index as u64 + 1);
                start.wait();
                for _ in 0..20_000 {
                    let r = rng(&mut state);
                    let vm = &vms[(r >> 16) as usize % vms.len()];
                    let category = CATEGORIES[(r >> 24) as usize % CATEGORIES.len()];
                    let mut block = allocate(vm, category, &mut state);
                    if (r >> 50).is_multiple_of(5) {
                        block = grow(block, &mut state);
                    }
                    let old = pool[(r >> 20) as usize % pool.len()]
                        .lock()
                        .unwrap()
                        .replace(block);
                    if let Some(old) = old {
                        release(old);
                    }
                }
                crate::flush_thread_caches();
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
    let mut live = before.clone();
    for entry in pool.iter() {
        if let Some(block) = entry.lock().unwrap().as_ref() {
            let index = slots.iter().position(|&slot| slot == block.slot).unwrap();
            live[index] += block.layout.size();
        }
    }
    for (slot, expected) in slots.iter().zip(live) {
        assert_eq!(
            account::live_bytes(*slot),
            expected,
            "live blocks in slot {slot}"
        );
    }
    for entry in pool.iter() {
        if let Some(block) = entry.lock().unwrap().take() {
            release(block);
        }
    }
    for (slot, before) in slots.iter().zip(before) {
        assert_eq!(
            account::live_bytes(*slot),
            before,
            "conservation in slot {slot}"
        );
    }
}

#[test]
fn a_dropped_vm_with_live_blocks_keeps_its_origin_until_they_are_freed() {
    let vm = certified();
    crate::use_thread_caches();
    let context = vm.context(AllocationCategory::Binary);
    let slot = context.account().slot();
    let layout = Layout::from_size_align(100, 8).unwrap();
    let block = context.with_scope(|| unsafe { GLOBAL.alloc(layout) });
    assert_eq!(arena::origin_of(block.addr()), slot);
    drop(context);
    drop(vm);
    // New VMs lease other slots while the old one still has a live block.
    let others: Vec<_> = (0..8).map(|_| VmAccounting::try_new().unwrap()).collect();
    for other in &others {
        for category in [AllocationCategory::Binary, AllocationCategory::Processes] {
            assert_ne!(other.context(category).account().slot(), slot);
        }
    }
    // Freed from a thread that never saw the VM: charged to the old origin.
    let handoff = Block {
        pointer: block,
        layout,
        slot,
        placed: slot,
    };
    assert_eq!(account::live_bytes(slot), 100);
    // Hold a second block in the retired origin until after the final
    // observation below: once the handed-off block is freed, the slot can
    // be leased again, and another test's allocation would race the read.
    // The origin accepts the new charge though its VM is long gone.
    let keeper_layout = Layout::from_size_align(60, 8).unwrap();
    let keeper = {
        let _origin = crate::enter_origin_slot(slot);
        unsafe { GLOBAL.alloc(keeper_layout) }
    };
    assert_eq!(arena::origin_of(keeper.addr()), slot);
    std::thread::spawn(move || release(handoff)).join().unwrap();
    assert_eq!(
        account::live_bytes(slot),
        60,
        "the cross-thread free released exactly the handed-off block"
    );
    release(Block {
        pointer: keeper,
        layout: keeper_layout,
        slot,
        placed: slot,
    });
    drop(others);
}

#[test]
fn creating_and_dropping_far_more_vms_than_arenas_exist_keeps_working() {
    GLOBAL.observe_global().unwrap();
    crate::use_thread_caches();
    assert!(arena::thread_has_caches());
    for round in 0..1500 {
        let vm = certified();
        let held = vm
            .context(AllocationCategory::Processes)
            .with_scope(|| Box::new([round as u8; 64]));
        assert_eq!(vm.snapshot().unwrap().processes, 64);
        drop(held);
        assert_eq!(vm.snapshot().unwrap().total, 0);
    }
}

#[test]
fn only_opted_in_threads_get_explicit_tcaches() {
    let vm = certified();
    let processes = vm.context(AllocationCategory::Processes);
    let churn = |processes: crate::AccountingContext| {
        processes.with_scope(|| {
            for index in 0..1000_u32 {
                drop(std::hint::black_box(Box::new([index as u8; 48])));
            }
        });
        arena::tcaches_created_by_this_thread()
    };
    let plain = std::thread::spawn({
        let processes = processes.clone();
        move || churn(processes)
    })
    .join()
    .unwrap();
    assert_eq!(
        plain, 0,
        "a thread that did not opt in makes no explicit tcache"
    );
    let scheduler = std::thread::spawn(move || {
        crate::use_thread_caches();
        churn(processes)
    })
    .join()
    .unwrap();
    assert_eq!(
        scheduler, 1,
        "one tcache for the one origin it allocated in"
    );
    assert_eq!(vm.snapshot().unwrap().total, 0);
}

#[test]
fn a_block_freed_after_its_thread_caches_are_destroyed_stays_exact() {
    struct Held(Option<Box<[u8; 200]>>);

    impl Drop for Held {
        fn drop(&mut self) {
            assert!(
                !arena::thread_has_caches(),
                "caches must be destroyed before the held block"
            );
        }
    }

    thread_local! { static HELD: std::cell::RefCell<Held> = const { std::cell::RefCell::new(Held(None)) }; }

    let vm = certified();
    let processes = vm.context(AllocationCategory::Processes);
    let charged = std::thread::spawn(move || {
        // TLS destructors run in reverse registration order.
        HELD.with(|_| {});
        crate::use_thread_caches();
        let value = processes.with_scope(|| std::hint::black_box(Box::new([9_u8; 200])));
        let slot = processes.account().slot();
        assert_eq!(arena::origin_of(value.as_ptr().addr()), slot);
        HELD.with(|held| held.borrow_mut().0 = Some(value));
        account::live_bytes(slot)
    })
    .join()
    .unwrap();
    assert_eq!(charged, 200);
    assert_eq!(vm.snapshot().unwrap().total, 0);
}

#[test]
fn handles_allocate_in_their_origin_and_grow_exactly() {
    let vm = certified();
    crate::use_thread_caches();
    let context = vm.context(AllocationCategory::Ets);
    let slot = context.account().slot();
    let mut values = context.with_scope(|| AllocVec::new_in(capture_allocator()));
    for index in 0_u64..50_000 {
        values.push(index);
    }
    assert_eq!(arena::origin_of(values.as_ptr().addr()), slot);
    assert_eq!(
        vm.snapshot().unwrap().ets,
        values.capacity() * size_of::<u64>()
    );
    values.truncate(10);
    values.shrink_to_fit();
    assert_eq!(vm.snapshot().unwrap().ets, 10 * size_of::<u64>());
    drop(values);
    assert_eq!(vm.snapshot().unwrap().total, 0);
}

#[test]
fn chunks_are_whole_and_aligned() {
    let vm = certified();
    crate::use_thread_caches();
    let layout = Layout::from_size_align(3 * CHUNK + 1, 4096).unwrap();
    let context = vm.context(AllocationCategory::Code);
    let block = context.with_scope(|| unsafe { GLOBAL.alloc(layout) });
    assert!(!block.is_null());
    for offset in [0, CHUNK, 2 * CHUNK, 3 * CHUNK] {
        assert_eq!(
            arena::origin_of(block.addr() + offset),
            context.account().slot()
        );
    }
    unsafe { GLOBAL.dealloc(block, layout) };
    assert_eq!(vm.snapshot().unwrap().code, 0);
}

#[test]
fn exhausted_arenas_fall_back_to_the_index_without_retrying() {
    const CASE: &str = "exhausted-arenas";
    if !is_child(CASE) {
        // Reserve most arena IDs at startup so only a few creations are needed.
        run_child(
            CASE,
            "provider::arena_tests::exhausted_arenas_fall_back_to_the_index_without_retrying",
            "narenas:4090",
        );
        return;
    }

    for expected in arena::arena_count().unwrap()..arena::ARENA_LIMIT {
        let mut id: std::ffi::c_uint = 0;
        let mut size = size_of_val(&id);
        // SAFETY: `arenas.create` returns an unsigned ID. A null write
        // argument requests the default extent hooks.
        let status = unsafe {
            tikv_jemalloc_sys::mallctl(
                c"arenas.create".as_ptr(),
                (&raw mut id).cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(status, 0);
        assert_eq!(id as usize, expected);
    }
    assert_eq!(arena::arena_count(), Some(arena::ARENA_LIMIT));

    let vm = certified();
    let context = vm.context(AllocationCategory::Processes);
    crate::use_thread_caches();
    assert!(arena::thread_has_caches());
    assert_eq!(account::placement(context.account().slot()), 0);
    let attempts = arena::arena_create_attempts();
    let allocate = || context.with_scope(|| std::hint::black_box(Box::new([0_u8; 17])));
    let first = allocate();
    assert_eq!(arena::arena_create_attempts(), attempts + 1);
    let second = allocate();
    assert_eq!(
        arena::arena_create_attempts(),
        attempts + 1,
        "the second allocation retried arena creation"
    );
    for block in [&first, &second] {
        assert!(GLOBAL.slim.tracks(block.as_ptr().addr()));
    }
    assert_eq!(vm.snapshot().unwrap().processes, 34);
    drop((first, second));
    assert_eq!(vm.snapshot().unwrap().total, 0);
    println!("allocator child finished");
}

#[test]
fn the_highest_explicit_tcache_id_is_released_at_thread_exit() {
    const CASE: &str = "highest-tcache";
    if !is_child(CASE) {
        run_child(
            CASE,
            "provider::arena_tests::the_highest_explicit_tcache_id_is_released_at_thread_exit",
            "",
        );
        return;
    }

    fn create() -> Result<std::ffi::c_uint, i32> {
        let mut id = 0;
        let mut size = size_of::<std::ffi::c_uint>();
        // SAFETY: `tcache.create` returns an unsigned ID.
        let status = unsafe {
            tikv_jemalloc_sys::mallctl(
                c"tcache.create".as_ptr(),
                (&raw mut id).cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if status == 0 { Ok(id) } else { Err(status) }
    }

    // Keep the lower IDs occupied until the isolated child exits.
    for id in 0..4093 {
        assert_eq!(create(), Ok(id));
    }
    let vm = certified();
    std::thread::spawn(move || {
        crate::use_thread_caches();
        release(allocate(&vm, AllocationCategory::Processes, &mut 42));
        assert!(create().is_err(), "the worker owns the last cache");
        // A second origin must still place and charge without a cache.
        let cacheless = allocate(&vm, AllocationCategory::Binary, &mut 43);
        assert_eq!(cacheless.placed, cacheless.slot);
        assert_eq!(vm.snapshot().unwrap().binary, cacheless.layout.size());
        release(cacheless);
        assert_eq!(vm.snapshot().unwrap().total, 0);
    })
    .join()
    .unwrap();
    assert_eq!(create(), Ok(4093), "the worker returned the last cache");
    println!("allocator child finished");
}

/// Automatic caches can be disabled independently of explicit origin caches.
#[test]
fn accounting_stays_exact_with_automatic_jemalloc_caches_off() {
    const CASE: &str = "automatic-tcache-off";
    if !is_child(CASE) {
        run_child(
            CASE,
            "provider::arena_tests::accounting_stays_exact_with_automatic_jemalloc_caches_off",
            "tcache:false",
        );
        return;
    }
    let mut enabled = true;
    let mut size = size_of::<bool>();
    // SAFETY: reading the boolean option into a boolean buffer.
    let status = unsafe {
        tikv_jemalloc_sys::mallctl(
            c"opt.tcache".as_ptr(),
            (&raw mut enabled).cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    assert_eq!(status, 0);
    assert!(!enabled, "the child runs with automatic caches off");
    let vm = certified();
    let mut state = 0x1234_5678_9abc_def1_u64;
    let indexed = allocate(&vm, AllocationCategory::Processes, &mut state);
    assert_eq!(indexed.placed, 0);
    assert!(GLOBAL.slim.tracks(indexed.pointer.addr()));
    crate::use_thread_caches();
    let placed = allocate(&vm, AllocationCategory::Processes, &mut state);
    assert_eq!(placed.placed, placed.slot);
    assert_eq!(
        vm.snapshot().unwrap().processes,
        indexed.layout.size() + placed.layout.size()
    );
    release(indexed);
    release(placed);
    assert_eq!(vm.snapshot().unwrap().total, 0);
    println!("allocator child finished");
}
