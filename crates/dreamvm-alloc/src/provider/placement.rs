//! The jemalloc provider's placement arithmetic, free of any FFI.
//!
//! Everything here is safe Rust over plain memory, so Miri can run it: the
//! chunk map that names the origin of a block, the `mallocx` flag words, and
//! the per-thread table of explicit tcache flags. `arena.rs` supplies the
//! jemalloc calls and the extent hooks that fill these structures.

use std::{
    alloc::Layout,
    ffi::c_int,
    sync::atomic::{AtomicU16, AtomicU32, Ordering},
};

/// Size and alignment granularity for mapped origin extents.
pub(crate) const CHUNK_SHIFT: usize = 21;
pub(crate) const CHUNK: usize = 1 << CHUNK_SHIFT;

/// Virtual-address bits the chunk map covers. An address above it is a host
/// address by definition, and the hook refuses to place a chunk there.
#[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
const VA_BITS: usize = 48;
#[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
pub(crate) const MAP_ENTRIES: usize = 1 << (VA_BITS - CHUNK_SHIFT);

/// `mallocx` alignment the plain fast path already guarantees.
const MIN_ALIGN: usize = 16;

/// `MALLOCX_ZERO`.
#[cfg(all(feature = "jemalloc", unix, target_pointer_width = "64"))]
pub(crate) const ZERO: c_int = 0x40;

/// `MALLOCX_TCACHE_NONE`: bypass every thread cache. Always exact.
pub(crate) const TCACHE_NONE: c_int = 1 << 8;

/// `MALLOCX_ARENA(arena)`. Never zero, so zero can mean "no arena yet".
pub(crate) const fn arena_flag(arena: u32) -> c_int {
    ((arena as c_int) + 1) << 20
}

/// `MALLOCX_TCACHE(id)`. Never zero.
pub(crate) const fn tcache_flag(id: u32) -> c_int {
    ((id as c_int) + 2) << 8
}

/// The flag word a block of `layout` needs: its alignment where the plain path
/// would not already give it. Allocation and free must agree on it.
#[inline]
pub(crate) fn align_flag(layout: Layout) -> c_int {
    if layout.align() <= MIN_ALIGN && layout.align() <= layout.size() {
        0
    } else {
        layout.align().trailing_zeros() as c_int
    }
}

/// Which origin slot each 2 MiB chunk of address space belongs to; `0` for
/// memory that is not an origin chunk (host memory, jemalloc's own metadata).
///
/// Entries are written once by the extent hook when it hands jemalloc a chunk
/// and are never cleared: the hook never lets a chunk go back to the system,
/// so a chunk stays with its arena for the life of the process.
#[derive(Clone, Copy)]
pub(crate) struct ChunkMap(&'static [AtomicU16]);

impl ChunkMap {
    pub(crate) const fn new(entries: &'static [AtomicU16]) -> Self {
        Self(entries)
    }

    /// The origin slot of the chunk holding `address`. One load.
    #[inline]
    pub(crate) fn lookup(self, address: usize) -> u16 {
        self.0
            .get(address >> CHUNK_SHIFT)
            .map_or(0, |entry| entry.load(Ordering::Relaxed))
    }

    /// Whether every chunk of `[base, base + len)` fits in the map.
    pub(crate) fn covers(self, base: usize, len: usize) -> bool {
        len > 0
            && base
                .checked_add(len)
                .is_some_and(|end| (end - 1) >> CHUNK_SHIFT < self.0.len())
    }

    /// Names `slot` the owner of every chunk of `[base, base + len)`. The
    /// range must be chunk aligned and covered.
    pub(crate) fn record(self, base: usize, len: usize, slot: u16) {
        debug_assert!(
            base.is_multiple_of(CHUNK) && len.is_multiple_of(CHUNK) && self.covers(base, len)
        );
        let start = base >> CHUNK_SHIFT;
        let end = (base + len) >> CHUNK_SHIFT;
        for entry in &self.0[start..end] {
            entry.store(slot, Ordering::Release);
        }
    }
}

/// A thread's explicit tcache flag per origin slot; `0` where none has been
/// made yet. A thread that never made a table uses [`TCACHE_NONE`].
pub(crate) struct TcacheFlags(&'static [AtomicU32]);

impl TcacheFlags {
    pub(crate) const fn new(entries: &'static [AtomicU32]) -> Self {
        Self(entries)
    }

    #[inline]
    pub(crate) fn get(&self, slot: u16) -> Option<c_int> {
        match self.0[usize::from(slot)].load(Ordering::Relaxed) {
            0 => None,
            word => Some(word as c_int),
        }
    }

    pub(crate) fn set(&self, slot: u16, flag: c_int) {
        self.0[usize::from(slot)].store(flag as u32, Ordering::Relaxed);
    }

    /// Every explicit tcache this table owns, as jemalloc tcache ids.
    pub(crate) fn ids(&self) -> impl Iterator<Item = u32> + '_ {
        self.0.iter().filter_map(|entry| {
            let flag = entry.load(Ordering::Relaxed) as c_int;
            (flag != 0 && flag != TCACHE_NONE).then(|| ((flag >> 8) - 2) as u32)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flag_words_are_nonzero_and_distinct_from_none() {
        assert_ne!(arena_flag(0), 0);
        assert_ne!(tcache_flag(0), 0);
        assert_ne!(tcache_flag(0), TCACHE_NONE);
        assert_eq!(arena_flag(3) >> 20, 4);
        assert_eq!((tcache_flag(5) >> 8) & 0xfff, 7);
    }

    #[test]
    fn alignment_is_requested_only_when_the_plain_path_would_not_give_it() {
        let layout = |size, align| Layout::from_size_align(size, align).unwrap();
        assert_eq!(align_flag(layout(24, 8)), 0);
        assert_eq!(align_flag(layout(64, 16)), 0);
        assert_eq!(align_flag(layout(64, 64)), 6);
        assert_eq!(
            align_flag(layout(8, 16)),
            4,
            "a block smaller than its alignment"
        );
        assert_eq!(align_flag(layout(1, 4096)), 12);
    }

    #[test]
    fn the_chunk_map_names_each_recorded_chunk_and_nothing_else() {
        static ENTRIES: [AtomicU16; 8] = [const { AtomicU16::new(0) }; 8];
        let map = ChunkMap::new(&ENTRIES);
        let base = 2 * CHUNK;
        map.record(base, 3 * CHUNK, 7);
        assert_eq!(map.lookup(base), 7);
        assert_eq!(map.lookup(base + 3 * CHUNK - 1), 7);
        assert_eq!(map.lookup(base - 1), 0);
        assert_eq!(map.lookup(base + 3 * CHUNK), 0);
        assert_eq!(map.lookup(usize::MAX), 0, "above the map is host");
        assert!(map.covers(0, 8 * CHUNK));
        assert!(!map.covers(CHUNK, 8 * CHUNK));
        assert!(!map.covers(usize::MAX - CHUNK, 2 * CHUNK), "no wraparound");
    }

    #[test]
    fn tcache_flags_round_trip_to_ids() {
        static ENTRIES: [AtomicU32; 6] = [const { AtomicU32::new(0) }; 6];
        let table = TcacheFlags::new(&ENTRIES);
        assert_eq!(table.get(3), None);
        table.set(3, tcache_flag(11));
        table.set(4, TCACHE_NONE);
        assert_eq!(table.get(3), Some(tcache_flag(11)));
        assert_eq!(table.get(4), Some(TCACHE_NONE));
        assert_eq!(table.ids().collect::<Vec<_>>(), vec![11]);
    }
}
