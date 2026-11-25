//! Origins: the accounts that allocations are charged to.
//!
//! An origin is one slot of a static table. Its counter is a set of
//! cache-padded stripes, and its slot number is what the allocator records
//! for every block charged to it (an arena chunk or an index entry), so a free
//! reaches the counter by indexing the table, not by holding a reference.
//!
//! [`Account`] is the owner's handle. While any clone lives the slot is
//! leased. When the last clone drops the slot is retired, and a retired slot
//! returns to the pool once its last tracked block is freed. Direct allocator
//! handles keep the account alive themselves. A recycled slot keeps whatever
//! placement state the provider attached to it.

use std::{
    cell::Cell,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering},
    },
};

/// Most origins alive or retired at once. Slot `0` means "no origin".
pub(crate) const MAX_ORIGINS: usize = 4094;
#[cfg(feature = "jemalloc")]
pub(crate) const MAX_ORIGINS_PLUS_ONE: usize = MAX_ORIGINS + 1;

// Each of the first `STRIPES - 1` threads to charge owns a stripe outright, so
// it updates its cache line with a plain load and store: no other thread ever
// writes it. Every later thread shares the last stripe, which is updated
// atomically. A read sums the stripes.
const STRIPES: usize = 64;
const SHARED_STRIPE: usize = STRIPES - 1;

// 128 bytes covers CPUs that fetch adjacent cache-line pairs.
#[repr(align(128))]
struct Stripe {
    bytes: AtomicUsize,
    /// Blocks tracked by the global allocator that can outlive the lease.
    blocks: AtomicUsize,
}

struct Slot {
    stripes: [Stripe; STRIPES],
    /// The provider's placement for this slot (for jemalloc, the arena flag);
    /// `0` until the provider attaches one.
    #[cfg_attr(not(feature = "jemalloc"), allow(dead_code))]
    placement: AtomicU32,
}

#[allow(clippy::declare_interior_mutable_const)]
const EMPTY_SLOT: Slot = Slot {
    stripes: [const {
        Stripe {
            bytes: AtomicUsize::new(0),
            blocks: AtomicUsize::new(0),
        }
    }; STRIPES],
    placement: AtomicU32::new(0),
};

static SLOTS: [Slot; MAX_ORIGINS + 1] = [EMPTY_SLOT; MAX_ORIGINS + 1];

/// A fixed-capacity stack of slots. The table lives in a static, so it must not
/// allocate: growth would be a stray block of the host process.
struct SlotStack {
    len: usize,
    slots: [u16; MAX_ORIGINS],
}

impl SlotStack {
    const fn new() -> Self {
        Self {
            len: 0,
            slots: [0; MAX_ORIGINS],
        }
    }

    fn len(&self) -> usize {
        self.len
    }

    fn get(&self, index: usize) -> u16 {
        self.slots[index]
    }

    /// Never fails: a slot is in at most one stack, and there are
    /// `MAX_ORIGINS` slots.
    fn push(&mut self, slot: u16) {
        self.slots[self.len] = slot;
        self.len += 1;
    }

    fn pop(&mut self) -> Option<u16> {
        self.len = self.len.checked_sub(1)?;
        Some(self.slots[self.len])
    }

    fn swap_remove(&mut self, index: usize) -> u16 {
        self.len -= 1;
        let slot = self.slots[index];
        self.slots[index] = self.slots[self.len];
        slot
    }
}

struct Table {
    /// The next never-used slot.
    next: usize,
    /// The last slot this table may hand out.
    last: usize,
    /// Slots that can be leased again.
    free: SlotStack,
    /// Slots whose owners are gone but whose blocks may not all be freed.
    retired: SlotStack,
}

impl Table {
    const fn new(first: usize, last: usize) -> Self {
        Self {
            next: first,
            last,
            free: SlotStack::new(),
            retired: SlotStack::new(),
        }
    }

    /// A slot no live block is charged to, or `None` if there is none.
    fn lease(&mut self) -> Option<u16> {
        let mut index = 0;
        while index < self.retired.len() {
            if live_blocks(self.retired.get(index)) == 0 {
                self.free.push(self.retired.swap_remove(index));
            } else {
                index += 1;
            }
        }
        if let Some(slot) = self.free.pop() {
            return Some(slot);
        }
        if self.next > self.last {
            return None;
        }
        let slot = self.next;
        self.next += 1;
        Some(u16::try_from(slot).expect("the origin table fits u16"))
    }
}

static TABLE: Mutex<Table> = Mutex::new(Table::new(1, MAX_ORIGINS));

// Bit `i` is set while stripe `i` has no owner. Stripes keep their counts when
// a thread gives one back, so the next owner continues from them and the sums
// stay exact. Taking a stripe acquires what the previous owner released.
static FREE_STRIPES: AtomicU64 = AtomicU64::new((1 << SHARED_STRIPE) - 1);

const UNASSIGNED: usize = usize::MAX;

thread_local! {
    // No destructor, so it stays readable during thread teardown.
    static STRIPE: Cell<usize> = const { Cell::new(UNASSIGNED) };
    // Gives the thread's stripe back when the thread exits.
    static OWNER: StripeOwner = const { StripeOwner };
}

struct StripeOwner;

impl Drop for StripeOwner {
    fn drop(&mut self) {
        let index = STRIPE.with(Cell::get);
        if index < SHARED_STRIPE {
            // Whatever still runs on this thread charges the shared stripe,
            // so nothing writes the owned one after it is handed on.
            STRIPE.with(|stripe| stripe.set(SHARED_STRIPE));
            FREE_STRIPES.fetch_or(1 << index, Ordering::Release);
        }
    }
}

fn take_free_stripe() -> Option<usize> {
    let mut free = FREE_STRIPES.load(Ordering::Relaxed);
    while free != 0 {
        let index = free.trailing_zeros() as usize;
        match FREE_STRIPES.compare_exchange_weak(
            free,
            free & !(1 << index),
            Ordering::Acquire,
            Ordering::Relaxed,
        ) {
            Ok(_) => return Some(index),
            Err(observed) => free = observed,
        }
    }
    None
}

#[inline]
fn stripe() -> usize {
    let index = STRIPE.with(Cell::get);
    if index == UNASSIGNED {
        return assign_stripe();
    }
    index
}

#[cold]
fn assign_stripe() -> usize {
    // Registering the exit hook may allocate, and that allocation charges
    // through here: it uses the shared stripe.
    STRIPE.with(|stripe| stripe.set(SHARED_STRIPE));
    let Some(index) = take_free_stripe() else {
        return SHARED_STRIPE;
    };
    if OWNER.try_with(|_| ()).is_err() {
        // Thread teardown: no hook can be registered, so no owned stripe.
        FREE_STRIPES.fetch_or(1 << index, Ordering::Release);
        return SHARED_STRIPE;
    }
    STRIPE.with(|stripe| stripe.set(index));
    index
}

#[inline]
fn add(slot: u16, bytes: usize, blocks: usize) {
    let index = stripe();
    let stripe = &SLOTS[usize::from(slot)].stripes[index];
    if index == SHARED_STRIPE {
        stripe.bytes.fetch_add(bytes, Ordering::Relaxed);
        if blocks != 0 {
            stripe.blocks.fetch_add(blocks, Ordering::Release);
        }
    } else {
        // This thread is the only writer of its stripe, so the sum needs no
        // atomic read-modify-write; readers see either value.
        stripe.bytes.store(
            stripe.bytes.load(Ordering::Relaxed).wrapping_add(bytes),
            Ordering::Relaxed,
        );
        if blocks != 0 {
            stripe.blocks.store(
                stripe.blocks.load(Ordering::Relaxed).wrapping_add(blocks),
                Ordering::Release,
            );
        }
    }
}

#[inline]
pub(crate) fn charge(slot: u16, bytes: usize) {
    add(slot, bytes, 0);
}

#[inline]
pub(crate) fn release(slot: u16, bytes: usize) {
    add(slot, bytes.wrapping_neg(), 0);
}

#[inline]
pub(crate) fn charge_block(slot: u16, bytes: usize) {
    add(slot, bytes, 1);
}

#[inline]
pub(crate) fn release_block(slot: u16, bytes: usize) {
    // Publish the byte release before the retired slot can be leased again.
    add(slot, bytes.wrapping_neg(), 1_usize.wrapping_neg());
}

fn live_blocks(slot: u16) -> usize {
    // Once the lease is retired, no stripe can gain blocks. A scan may miss
    // some frees, but it can only overestimate how many blocks remain. A resize
    // leaves the count unchanged even if it moves the block to a new address.
    SLOTS[usize::from(slot)]
        .stripes
        .iter()
        .fold(0_usize, |sum, stripe| {
            sum.wrapping_add(stripe.blocks.load(Ordering::Acquire))
        })
}

/// The live bytes of `slot`, exact when no thread is charging or releasing.
///
/// A block charged on one thread's stripe may be released on another's, so
/// single stripes wrap below zero and only the sum is meaningful. The sum
/// cannot overflow: it adds up the sizes of live allocations, which are
/// disjoint regions of the address space.
pub(crate) fn live_bytes(slot: u16) -> usize {
    SLOTS[usize::from(slot)]
        .stripes
        .iter()
        .fold(0_usize, |sum, stripe| {
            sum.wrapping_add(stripe.bytes.load(Ordering::Relaxed))
        })
}

/// The provider's placement word for `slot` (see [`Slot::placement`]).
#[cfg(feature = "jemalloc")]
#[inline]
pub(crate) fn placement(slot: u16) -> u32 {
    SLOTS[usize::from(slot)].placement.load(Ordering::Relaxed)
}

#[cfg(feature = "jemalloc")]
pub(crate) fn set_placement(slot: u16, word: u32) {
    SLOTS[usize::from(slot)]
        .placement
        .store(word, Ordering::Relaxed);
}

fn lock() -> std::sync::MutexGuard<'static, Table> {
    TABLE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The slot table has no free slot left.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Exhausted;

struct Lease {
    slot: u16,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let slot = self.slot;
        if slot != 0 {
            crate::scope::host_scope(|| lock().retired.push(slot));
        }
    }
}

/// An origin's owner handle. Clones share the slot.
#[derive(Clone)]
pub(crate) struct Account(Arc<Lease>);

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Account")
            .field(&self.slot())
            .field(&self.live_bytes())
            .finish()
    }
}

impl Account {
    /// Leases a slot and lets the provider attach its placement.
    ///
    /// The bookkeeping is host memory, so creating an account inside a scope
    /// charges nothing to that scope.
    pub(crate) fn try_new() -> Result<Self, Exhausted> {
        crate::scope::host_scope(|| {
            let Some(slot) = lock().lease() else {
                return Err(Exhausted);
            };
            let lease = Lease { slot };
            if !crate::provider::prepare_origin(slot) {
                // The lease retires the slot as it drops.
                return Err(Exhausted);
            }
            Ok(Self(Arc::new(lease)))
        })
    }

    /// The account of an origin that could not be leased: slot `0`, which
    /// charges nothing, so its allocations are host allocations.
    pub(crate) fn none() -> Self {
        crate::scope::host_scope(|| Self(Arc::new(Lease { slot: 0 })))
    }

    /// Like [`try_new`](Self::try_new), for callers that cannot run out.
    ///
    /// # Panics
    ///
    /// Panics if the origin table is exhausted.
    #[cfg(test)]
    pub(crate) fn new() -> Self {
        Self::try_new().expect("the origin table has a free slot")
    }

    #[inline]
    pub(crate) fn slot(&self) -> u16 {
        self.0.slot
    }

    pub(crate) fn live_bytes(&self) -> usize {
        live_bytes(self.slot())
    }

    /// Like [`live_bytes`](Self::live_bytes), but a read that races charges
    /// and releases on other stripes can momentarily see a release before its
    /// charge; report that as zero rather than a wrapped total.
    pub(crate) fn snapshot_bytes(&self) -> usize {
        let bytes = self.live_bytes();
        if bytes > isize::MAX as usize {
            0
        } else {
            bytes
        }
    }

    #[cfg(test)]
    pub(crate) fn is(&self, other: &Self) -> bool {
        self.slot() == other.slot()
    }

    /// Identity for comparing scopes without cloning the handle.
    pub(crate) fn id(&self) -> usize {
        usize::from(self.slot())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Slots near the top of the table that no other test leases.
    const FIRST: usize = MAX_ORIGINS - 40;

    #[test]
    fn a_retired_slot_is_reused_only_once_its_blocks_are_freed() {
        let mut table = Table::new(FIRST, FIRST + 3);
        let slot = table.lease().unwrap();
        charge_block(slot, 10);
        table.retired.push(slot);
        let other = table.lease().unwrap();
        assert_ne!(other, slot, "a slot with live bytes stays retired");
        release_block(slot, 10);
        let again = table.lease().unwrap();
        assert_eq!(again, slot, "freed bytes return the slot to the pool");
    }

    #[test]
    fn a_zero_byte_sample_does_not_recycle_a_retired_slot_with_a_live_block() {
        let mut table = Table::new(FIRST + 5, FIRST + 6);
        let slot = table.lease().unwrap();
        let bytes = size_of::<u64>();
        let block = {
            let _scope = crate::enter_origin_slot(slot);
            std::hint::black_box(Box::new(0_u64))
        };
        table.retired.push(slot);

        // Emulate a torn scan that missed a growth charge on one stripe but
        // saw the corresponding release on another. The block is still live.
        release(slot, bytes);
        assert_eq!(live_bytes(slot), 0);
        let leased = table.lease();
        charge(slot, bytes);

        drop(block);
        assert_ne!(leased, Some(slot));
        assert_eq!(table.lease(), Some(slot));
    }

    #[test]
    fn a_full_table_refuses_a_lease() {
        let mut table = Table::new(FIRST + 10, FIRST + 11);
        let slots = [table.lease().unwrap(), table.lease().unwrap()];
        charge_block(slots[0], 1);
        for slot in slots {
            table.retired.push(slot);
        }
        assert_eq!(table.lease(), Some(slots[1]), "the empty one comes back");
        assert_eq!(table.lease(), None, "the one with live bytes does not");
        release_block(slots[0], 1);
        assert_eq!(table.lease(), Some(slots[0]));
    }

    #[test]
    fn threads_that_exit_give_their_stripe_back_and_the_sums_stay_exact() {
        let mut table = Table::new(FIRST + 30, FIRST + 31);
        let slot = table.lease().unwrap();
        // Far more short-lived threads than there are owned stripes. Each
        // charges, and a later one releases what an earlier one charged.
        for round in 0..200_usize {
            std::thread::spawn(move || {
                charge(slot, 100 + round);
                release(slot, round);
            })
            .join()
            .unwrap();
        }
        assert_eq!(live_bytes(slot), 200 * 100);
        // The stripes were returned, so a new thread still owns one.
        let owned = std::thread::spawn(move || {
            charge(slot, 1);
            stripe() < SHARED_STRIPE
        })
        .join()
        .unwrap();
        assert!(owned, "a new thread gets an owned stripe");
        assert_eq!(live_bytes(slot), 200 * 100 + 1);
        release(slot, 200 * 100 + 1);
        assert_eq!(live_bytes(slot), 0);
    }
}
