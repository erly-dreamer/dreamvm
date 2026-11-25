//! The jemalloc provider against its own oracle: every live block sits in a
//! chunk owned by the origin it is charged to.

use super::{arena, placement::CHUNK};
use crate::{AllocationCategory, VmAccounting, account, capture_allocator, test_global::GLOBAL};
use allocator_api2::vec::Vec as AllocVec;
use std::{
    alloc::{GlobalAlloc, Layout},
    sync::{Arc, Barrier, Mutex, mpsc},
};

fn certified() -> VmAccounting {
    let accounting = VmAccounting::try_new().expect("origins available");
    accounting.certify_complete_contexts(GLOBAL.observe_global().unwrap());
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
fn a_cached_probe_confirms_only_the_installed_wrapper() {
    static NOT_INSTALLED: crate::Allocator<tikv_jemallocator::Jemalloc> =
        crate::Allocator::from_allocator(tikv_jemallocator::Jemalloc);

    assert!(arena::ready());
    crate::use_thread_caches();
    assert!(arena::thread_has_caches());
    assert!(matches!(
        NOT_INSTALLED.observe_global(),
        Err(crate::AccountingError::GlobalObservationUnavailable)
    ));
    GLOBAL.observe_global().unwrap();
    assert!(arena::thread_has_caches());
}

#[test]
fn cached_shrink_below_alignment_preserves_alignment_and_bytes() {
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
    let vms: Arc<Vec<VmAccounting>> = Arc::new((0..3).map(|_| certified()).collect());
    let slots: Vec<u16> = vms
        .iter()
        .map(|vm| vm.context(AllocationCategory::Processes).account().slot())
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
                    let category = [
                        AllocationCategory::Processes,
                        AllocationCategory::Binary,
                        AllocationCategory::Ets,
                    ][(r >> 24) as usize % 3];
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
    for entry in pool.iter() {
        if let Some(block) = entry.lock().unwrap().take() {
            release(block);
        }
    }
    for (slot, before) in slots.iter().zip(before) {
        assert_eq!(account::live_bytes(*slot), before, "conservation");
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
    std::thread::spawn(move || release(handoff)).join().unwrap();
    assert_eq!(account::live_bytes(slot), 0);
    drop(others);
}

#[test]
fn creating_and_dropping_far_more_vms_than_arenas_exist_keeps_working() {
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
    let vm = certified();
    let processes = vm.context(AllocationCategory::Processes);
    let (sender, receiver) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        crate::use_thread_caches();
        let value = processes.with_scope(|| Box::new([9_u8; 200]));
        sender.send(()).unwrap();
        // Dropped from a thread-local destructor, after the tcaches are gone.
        thread_local! { static HELD: std::cell::RefCell<Option<Box<[u8; 200]>>> = const { std::cell::RefCell::new(None) }; }
        HELD.with(|held| *held.borrow_mut() = Some(value));
    });
    receiver.recv().unwrap();
    worker.join().unwrap();
    assert_eq!(vm.snapshot().unwrap().total, 0);
}

#[test]
fn handles_allocate_in_their_origin_and_grow_exactly() {
    crate::use_thread_caches();
    let vm = certified();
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
    crate::use_thread_caches();
    let vm = certified();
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

/// With jemalloc's thread caches switched off, `tcache.create` fails and every
/// thread uses the cacheless path. Attribution and conservation stay exact.
/// The child process sets `_RJEM_MALLOC_CONF` (the prefixed `MALLOC_CONF`)
/// before jemalloc starts.
#[test]
fn accounting_stays_exact_with_jemalloc_thread_caches_off() {
    const CHILD: &str = "DREAMVM_ALLOC_TCACHE_OFF_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let mut enabled = false;
        let mut size = size_of::<bool>();
        // SAFETY: reading a boolean option into a boolean buffer.
        unsafe {
            tikv_jemalloc_sys::mallctl(
                c"opt.tcache".as_ptr(),
                (&raw mut enabled).cast(),
                &raw mut size,
                std::ptr::null_mut(),
                0,
            );
        }
        assert!(!enabled, "the child runs with thread caches off");
        let vm = certified();
        crate::use_thread_caches();
        let mut state = 0x1234_5678_9abc_def1_u64;
        let blocks: Vec<_> = (0..2000)
            .map(|_| allocate(&vm, AllocationCategory::Processes, &mut state))
            .collect();
        assert!(vm.snapshot().unwrap().processes > 0);
        for block in blocks {
            release(block);
        }
        assert_eq!(vm.snapshot().unwrap().total, 0);
        return;
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "provider::arena_tests::accounting_stays_exact_with_jemalloc_thread_caches_off",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .env("_RJEM_MALLOC_CONF", "tcache:false")
        .status()
        .unwrap();
    assert!(status.success());
}
