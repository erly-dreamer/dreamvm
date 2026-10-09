//! Cold reusable account coordinates, independent of TLS and allocation indexes.

use allocator_api2::{alloc::System, vec::Vec};
use std::{alloc::Layout, sync::Mutex};

#[derive(Debug)]
enum Slot {
    Occupied,
    Vacant(Option<usize>),
}

struct Pool {
    slots: Vec<Slot, System>,
    free: Option<usize>,
}

impl Pool {
    const fn new() -> Self {
        Self {
            slots: Vec::new_in(System),
            free: None,
        }
    }

    fn claim(&mut self) -> usize {
        if let Some(index) = self.free {
            let Some(Slot::Vacant(next)) = self.slots.get(index) else {
                std::process::abort();
            };
            self.free = *next;
            self.slots[index] = Slot::Occupied;
            return index;
        }
        let index = self.slots.len();
        let layout = index
            .checked_add(1)
            .and_then(|length| Layout::array::<Slot>(length).ok())
            .unwrap_or_else(|| std::alloc::handle_alloc_error(Layout::new::<Slot>()));
        if self.slots.try_reserve(1).is_err() {
            std::alloc::handle_alloc_error(layout);
        }
        self.slots.push(Slot::Occupied);
        index
    }

    fn release(&mut self, index: usize) {
        let Some(slot @ Slot::Occupied) = self.slots.get_mut(index) else {
            std::process::abort();
        };
        *slot = Slot::Vacant(self.free);
        self.free = Some(index);
    }
}

static POOL: Mutex<Pool> = Mutex::new(Pool::new());

/// Owned by the original Account until its final Arc retires.
#[derive(Debug)]
pub(crate) struct SlotLease(usize);

impl SlotLease {
    pub(crate) fn index(&self) -> usize {
        self.0
    }
}

pub(crate) fn claim() -> SlotLease {
    let mut pool = POOL.lock().unwrap_or_else(|_| std::process::abort());
    SlotLease(pool.claim())
}

impl Drop for SlotLease {
    fn drop(&mut self) {
        // The final account retires off every index guard. Pool storage uses
        // System directly; this return cannot allocate or consult destroyed TLS.
        let mut pool = POOL.lock().unwrap_or_else(|_| std::process::abort());
        pool.release(self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::Pool;

    #[test]
    fn released_coordinates_reuse_storage_without_touching_live_slots() {
        let mut pool = Pool::new();
        let first = pool.claim();
        let second = pool.claim();
        assert_ne!(first, second);
        let capacity = pool.slots.capacity();
        pool.release(first);
        for _ in 0..64 {
            assert_eq!(pool.claim(), first);
            assert_eq!(pool.slots.len(), 2);
            assert_eq!(pool.slots.capacity(), capacity);
            pool.release(first);
        }
        pool.release(second);
        assert_eq!(pool.claim(), second);
        assert_eq!(pool.claim(), first);
    }
}
