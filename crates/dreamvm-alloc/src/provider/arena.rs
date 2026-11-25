//! Jemalloc origin arenas: the origin of a block is where it lives.
//!
//! Each origin slot owns one explicit jemalloc arena, created with extent
//! hooks that wrap jemalloc's default hooks. The `alloc` hook rounds every
//! request up to whole 2 MiB chunks at 2 MiB alignment and writes the origin
//! slot of each chunk into a static [`ChunkMap`]; there is no `dalloc` hook,
//! so jemalloc retains extents instead of unmapping them and a chunk never
//! leaves its arena. The origin of any pointer is then one load of the map.
//! The size of a block is the layout `dealloc` receives, so a free needs no
//! other lookup.
//!
//! Blocks are allocated with `MALLOCX_ARENA(arena)` and a thread cache that
//! only ever holds that arena's blocks: an explicit per-thread tcache for
//! scheduler threads that opted in, `MALLOCX_TCACHE_NONE` for every other
//! thread and for any thread whose caches are gone. Host allocations use
//! jemalloc's automatic arenas and caches, so a block's chunk names its origin
//! exactly. Nothing here allocates through the global allocator, and the hooks
//! never unwind.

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
const ARENA_LIMIT: usize = 4096;
const TCACHE_LIMIT: u32 = 4093;

const UNINITIALIZED: u8 = 0;
const READY: u8 = 1;
const FAILED: u8 = 2;

static STATE: AtomicU8 = AtomicU8::new(UNINITIALIZED);
static INIT: Mutex<()> = Mutex::new(());
static CHUNKS: OnceLock<ChunkMap> = OnceLock::new();

/// jemalloc's default hooks, read once from arena 0.
static DEFAULT_HOOKS: OnceLock<ExtentHooks> = OnceLock::new();

/// The one hook table every origin arena shares; the hooks learn which arena
/// they serve from their `arena_ind` argument.
static HOOKS: Hooks = Hooks(std::cell::UnsafeCell::new(ExtentHooks::EMPTY));

struct Hooks(std::cell::UnsafeCell<ExtentHooks>);

// SAFETY: written once under `INIT` before `STATE` becomes `READY`, and only
// read (by jemalloc) afterwards.
unsafe impl Sync for Hooks {}

/// The origin slot served by each arena index, `0` while unknown.
static SLOT_OF_ARENA: [AtomicU16; ARENA_LIMIT] = [const { AtomicU16::new(0) }; ARENA_LIMIT];

static ARENAS: Mutex<()> = Mutex::new(());

// Explicit tcaches made by the calling thread, for tests of who gets one.
#[cfg(test)]
thread_local! { static TCACHES_CREATED: Cell<usize> = const { Cell::new(0) }; }

#[cfg(test)]
pub(crate) fn tcaches_created_by_this_thread() -> usize {
    TCACHES_CREATED.with(Cell::get)
}

type AllocHook = unsafe extern "C" fn(
    *mut ExtentHooks,
    *mut c_void,
    usize,
    usize,
    *mut bool,
    *mut bool,
    c_uint,
) -> *mut c_void;
type DallocHook = unsafe extern "C" fn(*mut ExtentHooks, *mut c_void, usize, bool, c_uint) -> bool;
type DestroyHook = unsafe extern "C" fn(*mut ExtentHooks, *mut c_void, usize, bool, c_uint);
type RangeHook =
    unsafe extern "C" fn(*mut ExtentHooks, *mut c_void, usize, usize, usize, c_uint) -> bool;
type SplitHook =
    unsafe extern "C" fn(*mut ExtentHooks, *mut c_void, usize, usize, usize, bool, c_uint) -> bool;
type MergeHook = unsafe extern "C" fn(
    *mut ExtentHooks,
    *mut c_void,
    usize,
    *mut c_void,
    usize,
    bool,
    c_uint,
) -> bool;

/// jemalloc's `extent_hooks_t`.
#[repr(C)]
#[derive(Clone, Copy)]
struct ExtentHooks {
    alloc: Option<AllocHook>,
    dalloc: Option<DallocHook>,
    destroy: Option<DestroyHook>,
    commit: Option<RangeHook>,
    decommit: Option<RangeHook>,
    purge_lazy: Option<RangeHook>,
    purge_forced: Option<RangeHook>,
    split: Option<SplitHook>,
    merge: Option<MergeHook>,
}

impl ExtentHooks {
    const EMPTY: Self = Self {
        alloc: None,
        dalloc: None,
        destroy: None,
        commit: None,
        decommit: None,
        purge_lazy: None,
        purge_forced: None,
        split: None,
        merge: None,
    };
}

/// Whether origin arenas are in use. The first call sets them up; a setup
/// that cannot be done (no address space for the map, no `arena.0` hooks)
/// leaves the provider on the slim index for the life of the process.
#[inline]
pub(crate) fn ready() -> bool {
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
    let ok = map_chunks() && read_default_hooks();
    if ok {
        let mut hooks = *DEFAULT_HOOKS.get().expect("set by read_default_hooks");
        hooks.alloc = Some(origin_alloc);
        hooks.dalloc = None;
        hooks.destroy = None;
        // SAFETY: nothing else touches the table before `READY` is published.
        unsafe { *HOOKS.0.get() = hooks };
    }
    STATE.store(if ok { READY } else { FAILED }, Ordering::Release);
    ok
}

/// Reserves the chunk map: one `u16` per 2 MiB of address space, untouched
/// pages costing nothing.
fn map_chunks() -> bool {
    let bytes = MAP_ENTRIES * std::mem::size_of::<AtomicU16>();
    // SAFETY: an anonymous private mapping, never unmapped.
    let pointer = unsafe {
        libc::mmap(
            ptr::null_mut(),
            bytes,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE,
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
    let mut defaults: *const ExtentHooks = ptr::null();
    let mut size = std::mem::size_of::<*const ExtentHooks>();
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
    DEFAULT_HOOKS.set(unsafe { *defaults }).is_ok()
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
    _hooks: *mut ExtentHooks,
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
    let Some(rounded) = size.checked_add(CHUNK - 1).map(|n| n & !(CHUNK - 1)) else {
        return ptr::null_mut();
    };
    let (Some(defaults), Some(map)) = (DEFAULT_HOOKS.get(), chunks()) else {
        return ptr::null_mut();
    };
    let Some(default_alloc) = defaults.alloc else {
        return ptr::null_mut();
    };
    let mut table = *defaults;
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
    if !map.covers(block.addr(), rounded) {
        // A chunk the map cannot name must not become an origin block.
        if let Some(default_dalloc) = defaults.dalloc {
            // SAFETY: returning exactly the extent just obtained.
            unsafe { default_dalloc(&raw mut table, block, rounded, true, arena) };
        }
        return ptr::null_mut();
    }
    let slot = SLOT_OF_ARENA
        .get(arena as usize)
        .map_or(0, |slot| slot.load(Ordering::Acquire));
    map.record(block.addr(), rounded, slot);
    block
}

// --- arenas ---------------------------------------------------------------

/// Gives `slot` its arena if the provider is on arenas and it has none yet.
/// `false` means the process cannot hold another arena.
pub(crate) fn prepare(slot: u16) -> bool {
    !ready() || ensure_arena(slot)
}

fn ensure_arena(slot: u16) -> bool {
    if account::placement(slot) != 0 {
        return true;
    }
    create_arena(slot)
}

#[cold]
fn create_arena(slot: u16) -> bool {
    let _serial = ARENAS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if account::placement(slot) != 0 {
        return true;
    }
    let mut hooks: *const ExtentHooks = HOOKS.0.get();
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
            std::mem::size_of::<*const ExtentHooks>(),
        )
    };
    if failed != 0 || arena as usize >= ARENA_LIMIT {
        return false;
    }
    // Published before the arena is handed out, so every extent its hook
    // creates from now on names this slot.
    SLOT_OF_ARENA[arena as usize].store(slot, Ordering::Release);
    account::set_placement(slot, arena_flag(arena) as u32);
    true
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

/// Runs `probe` as though this thread had no explicit caches.
pub(crate) fn without_thread_caches<R>(probe: impl FnOnce() -> R) -> R {
    struct Restore<'a>(
        &'a Cell<Option<&'static [AtomicU32]>>,
        Option<&'static [AtomicU32]>,
    );
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            self.0.set(self.1);
        }
    }
    TABLE.with(|table| {
        let _restore = Restore(table, table.take());
        probe()
    })
}

/// Returns the calling thread's cached blocks to their arenas, for a
/// scheduler that is about to park.
pub(crate) fn flush_thread_caches() {
    let Some(entries) = TABLE.with(Cell::get) else {
        return;
    };
    for id in TcacheFlags::new(entries).ids() {
        let mut name = [0_u8; 32];
        let text = tcache_flush_name(id, &mut name);
        // SAFETY: a NUL-terminated control name for a tcache this thread owns.
        unsafe {
            je::mallctl(
                text.as_ptr().cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
            );
        }
    }
}

/// `tcache.<id>.flush\0` written without allocating.
fn tcache_flush_name(id: u32, buffer: &mut [u8; 32]) -> &[u8] {
    let mut digits = [0_u8; 10];
    let mut count = 0;
    let mut rest = id;
    loop {
        digits[count] = b'0' + (rest % 10) as u8;
        count += 1;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    let mut length = 0;
    for byte in b"tcache." {
        buffer[length] = *byte;
        length += 1;
    }
    for index in (0..count).rev() {
        buffer[length] = digits[index];
        length += 1;
    }
    for byte in b".flush\0" {
        buffer[length] = *byte;
        length += 1;
    }
    &buffer[..length]
}

/// The tcache flag for `slot` on this thread: its explicit tcache, made on
/// first use, or `MALLOCX_TCACHE_NONE`.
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
    let flag = if failed == 0 && id < TCACHE_LIMIT {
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
        if !ensure_arena(slot) {
            return Placed::NoArena;
        }
        word = account::placement(slot);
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
