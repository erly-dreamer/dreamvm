//! Jemalloc origin arenas: the origin of a block is where it lives.
//!
//! An opted-in thread can give an origin an explicit jemalloc arena with
//! extent hooks that wrap jemalloc's default hooks. The `alloc` hook rounds
//! origin extent mappings up to whole 2 MiB chunks and records their slots in a
//! static [`ChunkMap`]. The full mapping stays reserved so another origin
//! cannot share any of its chunks. Jemalloc only reuses the requested extent,
//! so any rounded suffix consumes virtual address space for the process's
//! lifetime. The origin of a pointer is one load of the map.
//! The size of a block is the layout `dealloc` receives, so a free needs no
//! other lookup.
//!
//! Placed allocations pass `MALLOCX_ARENA(arena)` and use a per-origin explicit
//! tcache when available. Operations on a placed block use `MALLOCX_TCACHE_NONE`
//! if its thread has no such cache. Host allocations use jemalloc's automatic
//! arenas and caches. Nothing here allocates through the global allocator, and
//! the hooks never unwind.

use super::placement::{
    CHUNK, ChunkMap, MAP_ENTRIES, TCACHE_NONE, TcacheFlags, ZERO, align_flag, arena_flag,
    tcache_flag,
};
use crate::account;
use std::{
    alloc::Layout,
    cell::Cell,
    ffi::{c_int, c_uint, c_void},
    ptr,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU8, AtomicU16, AtomicU32, Ordering},
    },
};
use tikv_jemalloc_sys as je;

// jemalloc's own limits (`MALLOCX_ARENA_LIMIT`, `MALLOCX_TCACHE` ids).
pub(super) const ARENA_LIMIT: usize = 4095;
const MAX_TCACHE_ID: u32 = 4093;

// A failed placement attempt stays with the slot. Origin arenas are retained
// for the life of the process, and this word cannot encode an arena flag.
const NO_ARENA: u32 = u32::MAX;

const UNINITIALIZED: u8 = 0;
const READY: u8 = 1;
const FAILED: u8 = 2;

static STATE: AtomicU8 = AtomicU8::new(UNINITIALIZED);
static INIT: Mutex<()> = Mutex::new(());
static CHUNKS: OnceLock<ChunkMap> = OnceLock::new();

/// jemalloc's default hooks, read once from arena 0.
static DEFAULT_HOOKS: OnceLock<je::extent_hooks_t> = OnceLock::new();

/// The one hook table every origin arena shares; the hooks learn which arena
/// they serve from their `arena_ind` argument.
static HOOKS: OnceLock<Hooks> = OnceLock::new();

struct Hooks(std::cell::UnsafeCell<je::extent_hooks_t>);

// SAFETY: initialized before `STATE` becomes `READY`, then read by jemalloc.
unsafe impl Sync for Hooks {}

/// The origin slot served by each arena index, `0` while unknown.
static SLOT_OF_ARENA: [AtomicU16; ARENA_LIMIT] = [const { AtomicU16::new(0) }; ARENA_LIMIT];

static ARENAS: Mutex<()> = Mutex::new(());

#[cfg(test)]
thread_local! {
    static ARENA_CREATE_ATTEMPTS: Cell<usize> = const { Cell::new(0) };
    static TCACHES_CREATED: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(super) fn arena_create_attempts() -> usize {
    ARENA_CREATE_ATTEMPTS.with(Cell::get)
}

#[cfg(test)]
pub(crate) fn tcaches_created_by_this_thread() -> usize {
    TCACHES_CREATED.with(Cell::get)
}

/// Whether origin arenas are in use. The first call sets them up; a setup
/// that cannot be done (no address space for the map, no `arena.0` hooks)
/// leaves the provider on the slim index for the life of the process.
#[inline]
fn ready() -> bool {
    match STATE.load(Ordering::Acquire) {
        READY => true,
        FAILED => false,
        _ => initialize(),
    }
}

#[cold]
fn initialize() -> bool {
    let _serial = INIT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match STATE.load(Ordering::Acquire) {
        READY => return true,
        FAILED => return false,
        _ => {}
    }
    let ok = read_default_hooks() && map_chunks();
    if ok {
        let mut hooks = *DEFAULT_HOOKS.get().expect("set by read_default_hooks");
        hooks.alloc = Some(origin_alloc);
        hooks.dalloc = None;
        hooks.destroy = None;
        let _ = HOOKS.set(Hooks(std::cell::UnsafeCell::new(hooks)));
    }
    STATE.store(if ok { READY } else { FAILED }, Ordering::Release);
    ok
}

/// Reserves the chunk map: one `u16` per 2 MiB of address space, untouched
/// pages costing nothing.
fn map_chunks() -> bool {
    let bytes = MAP_ENTRIES * std::mem::size_of::<AtomicU16>();
    let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
    #[cfg(target_os = "linux")]
    let flags = flags | libc::MAP_NORESERVE;
    // SAFETY: an anonymous private mapping, never unmapped.
    let pointer = unsafe {
        libc::mmap(
            ptr::null_mut(),
            bytes,
            libc::PROT_READ | libc::PROT_WRITE,
            flags,
            -1,
            0,
        )
    };
    if pointer == libc::MAP_FAILED {
        return false;
    }
    // SAFETY: the mapping is `MAP_ENTRIES` zeroed `u16`s, page aligned, and
    // lives for the rest of the process.
    let entries = unsafe {
        std::slice::from_raw_parts(pointer.cast::<AtomicU16>().cast_const(), MAP_ENTRIES)
    };
    CHUNKS.set(ChunkMap::new(entries)).is_ok()
}

fn read_default_hooks() -> bool {
    let mut defaults: *const je::extent_hooks_t = ptr::null();
    let mut size = std::mem::size_of::<*const je::extent_hooks_t>();
    // SAFETY: reading a pointer-sized value into a pointer-sized buffer.
    let failed = unsafe {
        je::mallctl(
            c"arena.0.extent_hooks".as_ptr(),
            ptr::from_mut(&mut defaults).cast(),
            &raw mut size,
            ptr::null_mut(),
            0,
        )
    };
    if failed != 0 || defaults.is_null() {
        return false;
    }
    // SAFETY: jemalloc returned its live default hook table.
    let defaults = unsafe { *defaults };
    defaults.alloc.is_some() && defaults.destroy.is_some() && DEFAULT_HOOKS.set(defaults).is_ok()
}

#[inline]
fn chunks() -> Option<ChunkMap> {
    CHUNKS.get().copied()
}

/// The origin slot a block was allocated for; `0` for a host block.
#[inline]
pub(crate) fn origin_of(address: usize) -> u16 {
    chunks().map_or(0, |map| map.lookup(address))
}

// --- extent hook ----------------------------------------------------------

/// Allocates whole chunks through jemalloc's default hook, and records which
/// origin owns them. Refuses an in-place expansion (`new_addr`), which makes
/// jemalloc move the block instead.
unsafe extern "C" fn origin_alloc(
    _hooks: *mut je::extent_hooks_t,
    new_addr: *mut c_void,
    size: usize,
    alignment: usize,
    zero: *mut bool,
    commit: *mut bool,
    arena: c_uint,
) -> *mut c_void {
    if !new_addr.is_null() {
        return ptr::null_mut();
    }
    let Some(defaults) = DEFAULT_HOOKS.get() else {
        return ptr::null_mut();
    };
    let Some(default_alloc) = defaults.alloc else {
        return ptr::null_mut();
    };
    let mut table = *defaults;
    let slot = SLOT_OF_ARENA
        .get(arena as usize)
        .map_or(0, |slot| slot.load(Ordering::Acquire));
    if slot == 0 {
        // During arena creation jemalloc requests metadata at its exact
        // configured huge-page alignment. Metadata carries no origin charge.
        // SAFETY: the default hook receives jemalloc's original request.
        return unsafe {
            default_alloc(&mut table, new_addr, size, alignment, zero, commit, arena)
        };
    }
    let (Some(rounded), Some(map)) = (size.checked_next_multiple_of(CHUNK), chunks()) else {
        return ptr::null_mut();
    };
    // SAFETY: jemalloc's own default hook, called with the arguments the
    // contract gives it, the size and alignment widened to whole chunks.
    let block = unsafe {
        default_alloc(
            &raw mut table,
            ptr::null_mut(),
            rounded,
            alignment.max(CHUNK),
            zero,
            commit,
            arena,
        )
    };
    if block.is_null() {
        return block;
    }
    // SAFETY: the block and commit state were returned by the default hook.
    unsafe { record_extent(&mut table, map, block, rounded, *commit, arena, slot) }
}

/// Records a new extent, or returns it to the backend if it cannot be named.
/// The block and its size and commit state must come from `table.alloc`.
unsafe fn record_extent(
    table: &mut je::extent_hooks_t,
    map: ChunkMap,
    block: *mut c_void,
    size: usize,
    committed: bool,
    arena: c_uint,
    slot: u16,
) -> *mut c_void {
    if !map.covers(block.addr(), size) {
        // The extent was never published. Destroy it even when jemalloc's
        // ordinary dalloc would retain it.
        if let Some(destroy) = table.destroy {
            // SAFETY: returning exactly the extent just obtained.
            unsafe { destroy(table, block, size, committed, arena) };
        }
        return ptr::null_mut();
    }
    map.record(block.addr(), size, slot);
    block
}

// --- arenas ---------------------------------------------------------------

pub(super) fn arena_count() -> Option<usize> {
    let mut count: c_uint = 0;
    let mut size = size_of_val(&count);
    // SAFETY: `arenas.narenas` returns an unsigned arena count.
    let status = unsafe {
        je::mallctl(
            c"arenas.narenas".as_ptr(),
            (&raw mut count).cast(),
            &raw mut size,
            ptr::null_mut(),
            0,
        )
    };
    (status == 0).then_some(count as usize)
}

#[cold]
fn create_arena(slot: u16) -> u32 {
    let _serial = ARENAS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let placement = account::placement(slot);
    if placement != 0 {
        return placement;
    }
    #[cfg(test)]
    ARENA_CREATE_ATTEMPTS.with(|attempts| attempts.set(attempts.get() + 1));
    // The vendor's create control indexes its arena metadata before checking
    // the arena limit. Check here while holding the placement lock.
    let hooks = HOOKS
        .get()
        .filter(|_| arena_count().is_some_and(|count| count < ARENA_LIMIT));
    let Some(hooks) = hooks else {
        account::set_placement(slot, NO_ARENA);
        return NO_ARENA;
    };
    let mut hooks: *const je::extent_hooks_t = hooks.0.get();
    let mut arena: c_uint = 0;
    let mut size = std::mem::size_of::<c_uint>();
    // SAFETY: `arenas.create` takes the hook table pointer and returns the new
    // arena's index; the table is static.
    let failed = unsafe {
        je::mallctl(
            c"arenas.create".as_ptr(),
            ptr::from_mut(&mut arena).cast(),
            &raw mut size,
            ptr::from_mut(&mut hooks).cast(),
            std::mem::size_of::<*const je::extent_hooks_t>(),
        )
    };
    let placement = if failed == 0 && (arena as usize) < ARENA_LIMIT {
        // Publish the slot before handing out the arena so its hook can
        // record the origin of each extent.
        SLOT_OF_ARENA[arena as usize].store(slot, Ordering::Release);
        arena_flag(arena) as u32
    } else {
        NO_ARENA
    };
    account::set_placement(slot, placement);
    placement
}

// --- thread caches --------------------------------------------------------

thread_local! {
    // The calling thread's explicit tcaches, once it opted in. Plain cells
    // with no destructor: frees consult them during thread teardown.
    static TABLE: Cell<Option<&'static [AtomicU32]>> = const { Cell::new(None) };
    static TORN_DOWN: Cell<bool> = const { Cell::new(false) };
    static OWNER: Owner = const { Owner };
}

/// Destroys the thread's tcaches when the thread exits.
struct Owner;

impl Drop for Owner {
    fn drop(&mut self) {
        // From here on every free on this thread uses `TCACHE_NONE`.
        let Some(entries) = TABLE.with(Cell::take) else {
            return;
        };
        TORN_DOWN.with(|torn| torn.set(true));
        for id in TcacheFlags::new(entries).ids() {
            let mut id = id;
            // SAFETY: destroying a tcache this thread created; it flushes its
            // blocks back to their arenas.
            unsafe {
                je::mallctl(
                    c"tcache.destroy".as_ptr(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::from_mut(&mut id).cast(),
                    std::mem::size_of::<u32>(),
                );
            }
        }
        // SAFETY: the table was mapped by `use_thread_caches` and nothing
        // reads it any more.
        unsafe {
            libc::munmap(
                entries.as_ptr().cast_mut().cast(),
                std::mem::size_of_val(entries),
            );
        }
    }
}

/// Gives the calling thread explicit tcaches for the origins it allocates in.
/// Only scheduler and dirty-scheduler threads should call this; every other
/// thread uses `MALLOCX_TCACHE_NONE`, which is exact and keeps the number of
/// explicit tcaches bounded by the scheduler set.
pub(crate) fn use_thread_caches() {
    if TABLE.with(|table| table.get().is_some()) || TORN_DOWN.with(Cell::get) || !ready() {
        return;
    }
    let bytes = crate::account::MAX_ORIGINS_PLUS_ONE * std::mem::size_of::<AtomicU32>();
    // SAFETY: an anonymous private mapping, unmapped by `Owner::drop`.
    let pointer = unsafe {
        libc::mmap(
            ptr::null_mut(),
            bytes,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if pointer == libc::MAP_FAILED {
        return;
    }
    // SAFETY: zeroed, page aligned, `MAX_ORIGINS_PLUS_ONE` entries.
    let entries = unsafe {
        std::slice::from_raw_parts(
            pointer.cast::<AtomicU32>().cast_const(),
            crate::account::MAX_ORIGINS_PLUS_ONE,
        )
    };
    TABLE.with(|table| table.set(Some(entries)));
    // Registers the exit-time destroy.
    OWNER.with(|_| {});
}

/// Whether the calling thread opted in to explicit caches, and so allocates in
/// origin arenas. Other threads take blocks from the backend and are tracked
/// in the slim index.
#[inline]
#[cfg(test)]
pub(crate) fn thread_has_caches() -> bool {
    TABLE.with(|table| table.get().is_some())
}

/// Returns the calling thread's cached blocks to their arenas. Nothing
/// calls this automatically; the park-time caller must invoke it itself.
pub(crate) fn flush_thread_caches() {
    let Some(entries) = TABLE.with(Cell::get) else {
        return;
    };
    for id in TcacheFlags::new(entries).ids() {
        let mut id = id;
        // SAFETY: `tcache.flush` takes the unsigned ID of a cache we own.
        let status = unsafe {
            je::mallctl(
                c"tcache.flush".as_ptr(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::from_mut(&mut id).cast(),
                std::mem::size_of::<c_uint>(),
            )
        };
        debug_assert_eq!(status, 0, "jemalloc tcache flush failed");
    }
}

/// The tcache flag for `slot` on this thread: its explicit tcache, made on
/// first use, or `MALLOCX_TCACHE_NONE`. A creation failure keeps the slot
/// cacheless until the thread exits.
#[inline]
fn tcache(slot: u16) -> c_int {
    let Some(entries) = TABLE.with(Cell::get) else {
        return TCACHE_NONE;
    };
    let table = TcacheFlags::new(entries);
    match table.get(slot) {
        Some(flag) => flag,
        None => create_tcache(&table, slot),
    }
}

#[cold]
fn create_tcache(table: &TcacheFlags, slot: u16) -> c_int {
    #[cfg(test)]
    TCACHES_CREATED.with(|count| count.set(count.get() + 1));
    let mut id: c_uint = 0;
    let mut size = std::mem::size_of::<c_uint>();
    // SAFETY: `tcache.create` returns the new tcache's id; its storage comes
    // from jemalloc's own base allocator, never the global allocator.
    let failed = unsafe {
        je::mallctl(
            c"tcache.create".as_ptr(),
            ptr::from_mut(&mut id).cast(),
            &raw mut size,
            ptr::null_mut(),
            0,
        )
    };
    let flag = if failed == 0 {
        debug_assert!(id <= MAX_TCACHE_ID);
        tcache_flag(id)
    } else {
        TCACHE_NONE
    };
    table.set(slot, flag);
    flag
}

// --- blocks ---------------------------------------------------------------

/// The result of trying to place a block in an origin's arena.
pub(crate) enum Placed {
    /// The calling thread did not opt in to explicit caches.
    NoCaches,
    /// The slot has no arena and cannot get one.
    NoArena,
    /// The block (null when the backend refused).
    Block(*mut u8),
}

/// Allocates in `slot`'s arena through the calling thread's explicit cache.
///
/// # Safety
///
/// `layout` must have a nonzero size.
#[inline]
pub(crate) unsafe fn alloc(slot: u16, layout: Layout, zeroed: bool) -> Placed {
    let Some(entries) = TABLE.with(Cell::get) else {
        return Placed::NoCaches;
    };
    let mut word = account::placement(slot);
    if word == 0 {
        word = create_arena(slot);
    }
    if word == NO_ARENA {
        return Placed::NoArena;
    }
    let table = TcacheFlags::new(entries);
    let cache = match table.get(slot) {
        Some(flag) => flag,
        None => create_tcache(&table, slot),
    };
    let flags = word as c_int | cache | align_flag(layout);
    let flags = if zeroed { flags | ZERO } else { flags };
    // SAFETY: a nonzero size and a flag word built from this arena and a
    // thread cache that only holds this arena's blocks.
    Placed::Block(unsafe { je::mallocx(layout.size(), flags) }.cast::<u8>())
}

/// Frees a block of `slot`.
///
/// # Safety
///
/// `pointer` must be a live block of `slot` allocated with `layout`.
#[inline]
pub(crate) unsafe fn dealloc(slot: u16, pointer: *mut u8, layout: Layout) {
    let flags = tcache(slot) | align_flag(layout);
    // SAFETY: the block's own size and alignment flag, and a cache that only
    // ever holds this arena's blocks.
    unsafe { je::sdallocx(pointer.cast(), layout.size(), flags) };
}

/// Resizes a block of `slot` within its arena. The charge moves by the size
/// difference, because a resize is the only operation that changes a live
/// block's bytes without allocating or freeing it. A refusal leaves the block,
/// its bytes and its charge as they were.
///
/// # Safety
///
/// `pointer` must be a live block of `slot` allocated with `old`, and
/// `new` must have a nonzero size and the same alignment as `old`.
#[inline]
pub(crate) unsafe fn realloc(slot: u16, pointer: *mut u8, old: Layout, new: Layout) -> *mut u8 {
    let flags = account::placement(slot) as c_int | tcache(slot) | align_flag(new);
    // SAFETY: the block's flags, the same arena and alignment; on null the
    // original is intact.
    let resized = unsafe { je::rallocx(pointer.cast(), new.size(), flags) }.cast::<u8>();
    if !resized.is_null() {
        if new.size() > old.size() {
            account::charge(slot, new.size() - old.size());
        } else {
            account::release(slot, old.size() - new.size());
        }
    }
    resized
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn an_unrepresentable_extent_is_unmapped_even_when_jemalloc_retains() {
        assert!(ready());
        let mut hooks = *DEFAULT_HOOKS.get().unwrap();
        let mut zero = false;
        let mut commit = true;
        // SAFETY: normal anonymous allocation from arena 0's default hooks.
        let block = unsafe {
            hooks.alloc.unwrap()(
                &mut hooks,
                ptr::null_mut(),
                CHUNK,
                CHUNK,
                &mut zero,
                &mut commit,
                0,
            )
        };
        assert!(!block.is_null());
        // SAFETY: this extent came from `hooks.alloc` and the empty map rejects it.
        let rejected =
            unsafe { record_extent(&mut hooks, ChunkMap::new(&[]), block, CHUNK, commit, 0, 1) };
        assert!(rejected.is_null());
        let mut residency = 0;
        // SAFETY: inspecting one page of a previously allocated range.
        let status = unsafe { libc::mincore(block, 1, &mut residency) };
        if status == 0 {
            // SAFETY: free the still-mapped extent before failing the test.
            unsafe { hooks.destroy.unwrap()(&mut hooks, block, CHUNK, commit, 0) };
        }
        assert_eq!(status, -1, "rejected extent still mapped");
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ENOMEM)
        );
    }
}
