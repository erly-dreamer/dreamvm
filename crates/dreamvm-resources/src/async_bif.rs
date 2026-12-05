//! Per-slot local process attribution for VM logging and diagnostics.
//!
//! The slot is optional enrichment: readers observe `None` on any thread
//! whose runtime owner has not installed a pid. No in-tree scheduler writes
//! it today; a runtime owner that wants pid-stamped diagnostics installs it
//! around each process slot with [`set_current_pid`] and clears it with
//! [`clear_current_pid`].

use std::cell::Cell;

use dreamvm_core_word::RawWord;
use erly_symbols::Pid as ErlyPid;

use crate::core_resource::CorePid;

/// Compact `(id, serial)` identity of the process executing in the current slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SlotPid {
    id: u32,
    serial: u32,
}

impl SlotPid {
    /// Construct a [`SlotPid`] from local `(id, serial)` numbers.
    #[inline]
    #[must_use]
    pub const fn new(id: u32, serial: u32) -> Self {
        Self { id, serial }
    }

    /// Return the local process index.
    #[inline]
    #[must_use]
    pub const fn id(self) -> u32 {
        self.id
    }

    /// Return the generation / serial counter.
    #[inline]
    #[must_use]
    pub const fn serial(self) -> u32 {
        self.serial
    }
}

impl From<ErlyPid> for SlotPid {
    fn from(pid: ErlyPid) -> Self {
        Self::new(pid.id(), pid.serial())
    }
}

impl From<&ErlyPid> for SlotPid {
    fn from(pid: &ErlyPid) -> Self {
        Self::new(pid.id(), pid.serial())
    }
}

impl From<CorePid> for SlotPid {
    fn from(pid: CorePid) -> Self {
        Self::new(pid.local_id(), u32::from(pid.generation()))
    }
}

impl From<(u32, u32)> for SlotPid {
    fn from((id, serial): (u32, u32)) -> Self {
        Self::new(id, serial)
    }
}

impl From<RawWord> for SlotPid {
    fn from(raw: RawWord) -> Self {
        match CorePid::from_raw(raw) {
            Some(cp) => Self::from(cp),
            None => Self::new(0, 0),
        }
    }
}

thread_local! {
    static CURRENT_SLOT_PID: Cell<Option<SlotPid>> = const { Cell::new(None) };
}

/// Install `pid` as the process executing in the current thread slot.
pub fn set_current_pid(pid: impl Into<SlotPid>) {
    CURRENT_SLOT_PID.with(|slot| slot.set(Some(pid.into())));
}

/// Clear the current thread slot's process attribution.
pub fn clear_current_pid() {
    CURRENT_SLOT_PID.with(|slot| slot.set(None));
}

/// Read the process executing in the current thread slot, if any.
#[must_use]
pub fn current_pid() -> Option<SlotPid> {
    CURRENT_SLOT_PID.with(Cell::get)
}
