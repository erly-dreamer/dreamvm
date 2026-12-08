#![forbid(unsafe_code)]

//! Native cooperative yielding BIF state machine and cold control-transfer outcomes.
//!
//! Replaces the legacy v1 shim's yielding and cold-outcome surface directly on
//! [`BifCtx`] and [`BifRet`] with zero `compat_v1` wrappers.

use core::cell::RefCell;
use core::fmt;
use core::hint::cold_path;

use dreamvm_core_heap::OriginAlloc;
use dreamvm_core_heap::ProcWordVec;
use dreamvm_core_heap::cold_resources::ColdResourceTable;
use dreamvm_core_heap::etf_wire::{LocalFunDecoder, LocalFunEncoder};
use dreamvm_core_word::{AtomTable, RawWord};

use crate::{BIF_RAW, BifCtx, BifErr, BifRet};

/// Erlang exception class (`error`, `exit`, `throw`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ExcClass {
    Error = 1,
    Exit = 2,
    Throw = 3,
}

/// `{Module, Function, Arity}` of a trap export.
pub type TrapMfa = (&'static str, &'static str, u8);

/// The calling VM's export table, as a slice of a yielding BIF sees it now.
#[derive(Clone, Copy)]
pub struct LiveExports<'a> {
    /// Whether `M:F/A` is an active export entry: loaded code's export, a
    /// BIF, or an activated stub (`erts_active_export_entry`).
    pub active: &'a dyn Fn(u32, u32, u32) -> bool,
    /// Finds or makes the entry for `M:F/A` (`erts_export_get_or_make_stub`).
    pub make_stub: &'a dyn Fn(u32, u32, u32),
    /// Resolves a decoded fun of a loaded module generation to that local fun.
    pub local_funs: Option<&'a dyn LocalFunDecoder>,
    /// Resolves a local BEAM closure to its wire metadata when encoding ETF.
    pub local_fun_encoder: Option<&'a dyn LocalFunEncoder>,
}

/// Step result returned by a [`CoreYieldingBif`] slice.
pub enum CoreYieldStep {
    Yielded {
        reductions: u32,
    },
    BudgetExhausted {
        reductions: u32,
    },
    /// The call gives up the rest of the turn without billing it.
    GiveUp {
        reductions: u32,
    },
    /// The call continues in its module's Erlang definition, as
    /// [`decline_call`] makes it before any work: the BIF met input that the
    /// Erlang code rejects with a stacktrace of its own. Only a BIF that
    /// `CoreBifRegistry::declines_to_erlang` lists may decline, since its
    /// module keeps that definition's entry.
    Decline {
        reductions: u32,
    },
    Complete {
        result: RawWord,
        reductions: u32,
    },
    Exception {
        class: ExcClass,
        reason_raw: RawWord,
        is_nif_error: bool,
        reductions: u32,
    },
    /// The BIF fails as an ordinary call would with `err` and `culprit`.
    Failed {
        err: BifErr,
        culprit: RawWord,
        reductions: u32,
    },
}

/// A BIF's work split into bounded slices, like OTP's `BIF_TRAP` continuation.
///
/// The runtime parks it on the calling process between slices and resumes it
/// on the process's next turn, so other processes run in between. Every heap
/// word it needs across slices lives in `roots`, or in itself where
/// [`Self::visit_roots`] shows it: the runtime traces and updates both when the
/// process's heap is collected.
pub trait CoreYieldingBif: Send + 'static {
    /// Runs one slice of at most about `reductions_budget` reductions.
    fn step(
        &mut self,
        ctx: &mut BifCtx<'_>,
        atoms: &AtomTable,
        resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
    ) -> CoreYieldStep;

    /// Runs one slice as [`Self::step`] does, for work that depends on the
    /// code loaded at that moment (see [`LiveExports`]). The runtime calls
    /// this, so a parked call consults the code server again on every turn.
    fn step_with_exports(
        &mut self,
        ctx: &mut BifCtx<'_>,
        atoms: &AtomTable,
        resources: &mut ColdResourceTable,
        roots: &mut ProcWordVec,
        reductions_budget: u32,
        exports: LiveExports<'_>,
    ) -> CoreYieldStep {
        let _ = exports;
        self.step(ctx, atoms, resources, roots, reductions_budget)
    }

    /// Visits every heap word the work holds itself, outside `roots`.
    ///
    /// Work over many words keeps them here: a collection updates them in
    /// place, and a slice between collections copies none.
    fn visit_roots(&mut self, visit: &mut dyn FnMut(&mut RawWord)) {
        let _ = visit;
    }

    /// The export OTP's BIF traps to when it is not the BIF's own
    /// (`erts_init_trap_export`). While the call is parked the process is in
    /// that function: a `running` trace reports it in the `out` and `in`
    /// events.
    fn trap_mfa(&self) -> Option<TrapMfa> {
        None
    }
}

/// Cold control-transfer payload stashed when `BifRet` returns [`BifRet::cold_outcome`] (`0x77D`).
pub enum BifColdOutcome {
    Exception {
        class: ExcClass,
        reason_raw: RawWord,
        is_nif_error: bool,
    },
    /// Continue as `work` over `roots` in later slices.
    Yield {
        work: Box<dyn CoreYieldingBif>,
        roots: ProcWordVec,
    },
    /// [`decline_call`]: run the function's Erlang definition instead.
    NotHandled,
    /// Continue as a call to the Erlang function `module:function` with
    /// `args`, which returns to the BIF's caller (OTP's `BIF_TRAP` to an
    /// export such as `re:grun/3`).
    Trap {
        module: &'static str,
        function: &'static str,
        args: ProcWordVec,
    },
    /// The call started a dirty NIF job off the scheduler. The caller parks until
    /// the job signals completion, then the same call runs again to take its result.
    AwaitDirty,
}

impl fmt::Debug for BifColdOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exception {
                class,
                reason_raw,
                is_nif_error,
            } => f
                .debug_struct("Exception")
                .field("class", class)
                .field("reason_raw", &format_args!("0x{:016x}", reason_raw.0))
                .field("is_nif_error", is_nif_error)
                .finish(),
            Self::NotHandled => f.write_str("NotHandled"),
            Self::Trap {
                module, function, ..
            } => write!(f, "Trap({module}:{function})"),
            Self::Yield { roots, .. } => {
                write!(f, "Yield(<CoreYieldingBif>, {} roots)", roots.len())
            }
            Self::AwaitDirty => f.write_str("AwaitDirty"),
        }
    }
}

thread_local! {
    static PENDING_COLD_PRESENT: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    static PENDING_COLD_OUTCOME: RefCell<Option<Box<BifColdOutcome>>> = const { RefCell::new(None) };
}

#[cold]
#[inline(never)]
fn stash_pending_cold_outcome(cold: Box<BifColdOutcome>) {
    cold_path();
    PENDING_COLD_PRESENT.with(|f| f.set(true));
    PENDING_COLD_OUTCOME.with(|cell| {
        *cell.borrow_mut() = Some(cold);
    });
}

/// Takes any cold outcome stashed by a `CoreBifFn` call returning [`BifRet::cold_outcome`].
#[must_use]
pub fn take_pending_cold_outcome() -> Option<Box<BifColdOutcome>> {
    PENDING_COLD_PRESENT.with(|f| {
        if !f.get() {
            return None;
        }
        f.set(false);
        PENDING_COLD_OUTCOME.with(|cell| cell.borrow_mut().take())
    })
}

/// Clears any stale cold outcome in TLS (`0` writes when absent).
#[inline(always)]
pub fn clear_pending_cold_outcome() {
    PENDING_COLD_PRESENT.with(|f| {
        if f.get() {
            clear_pending_cold_outcome_slow(f);
        }
    });
}

#[cold]
#[inline(never)]
fn clear_pending_cold_outcome_slow(flag: &core::cell::Cell<bool>) {
    cold_path();
    flag.set(false);
    PENDING_COLD_OUTCOME.with(|cell| {
        *cell.borrow_mut() = None;
    });
}

/// Parks the caller on its running dirty NIF job ([`BifColdOutcome::AwaitDirty`]).
#[must_use]
pub fn await_dirty_bif_ret<'call>() -> BifRet<'call> {
    stash_pending_cold_outcome(Box::new(BifColdOutcome::AwaitDirty));
    BifRet::cold_outcome(BIF_RAW)
}

/// Continues the call as `work` over `roots` in later slices, which the runtime
/// can spread across the caller's turns.
///
/// The BIF is not called again. A call site that cannot park its caller, such as
/// a guard, runs the slices to completion within the turn.
pub fn yield_core_bif<'call>(work: Box<dyn CoreYieldingBif>, roots: ProcWordVec) -> BifRet<'call> {
    stash_pending_cold_outcome(Box::new(BifColdOutcome::Yield { work, roots }));
    BifRet::cold_outcome(BIF_RAW)
}

/// Continues the call as `module:function(args...)`, an Erlang function
/// that returns to this BIF's caller (OTP's `BIF_TRAP`).
#[cold]
#[inline(never)]
pub fn trap_to<'call>(
    module: &'static str,
    function: &'static str,
    args: &[RawWord],
) -> BifRet<'call> {
    let mut words = ProcWordVec::with_capacity_in(args.len(), OriginAlloc::new());
    words.extend_from_slice(args);
    stash_pending_cold_outcome(Box::new(BifColdOutcome::Trap {
        module,
        function,
        args: words,
    }));
    BifRet::cold_outcome(BIF_RAW)
}

/// Declines the native fast path so the runtime invokes the BEAM module's Erlang definition.
#[cold]
#[inline(never)]
pub fn decline_call<'call>() -> BifRet<'call> {
    stash_pending_cold_outcome(Box::new(BifColdOutcome::NotHandled));
    BifRet::cold_outcome(BIF_RAW)
}

/// Raises with a reason already encoded on the caller's heap. A pending
/// control transfer owns the cold slot until the dispatcher consumes it.
#[doc(hidden)]
#[cold]
pub fn raise_bif_term<'call>(class: ExcClass, reason: crate::BifVal<'call>) -> BifRet<'call> {
    if PENDING_COLD_PRESENT.with(core::cell::Cell::get) {
        return BifRet::err(BifErr::SystemLimit);
    }
    raise_cold_raw(class, reason.raw(BIF_RAW))
}

/// Raises a cold Erlang exception with an already-materialized `reason_raw` term.
#[cold]
#[inline(never)]
pub fn raise_cold_raw<'call>(class: ExcClass, reason_raw: RawWord) -> BifRet<'call> {
    stash_pending_cold_outcome(Box::new(BifColdOutcome::Exception {
        class,
        reason_raw,
        is_nif_error: false,
    }));
    BifRet::cold_outcome(BIF_RAW)
}

/// Raises a cold `erlang:nif_error/1,2` exception with an already-materialized `reason_raw` term.
#[cold]
#[inline(never)]
pub fn raise_nif_error_raw<'call>(reason_raw: RawWord) -> BifRet<'call> {
    stash_pending_cold_outcome(Box::new(BifColdOutcome::Exception {
        class: ExcClass::Error,
        reason_raw,
        is_nif_error: true,
    }));
    BifRet::cold_outcome(BIF_RAW)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bif_exception_refuses_to_replace_a_pending_control_transfer() {
        let _ = decline_call();
        let ret = raise_bif_term(ExcClass::Throw, crate::BifVal::nil());
        assert_eq!(ret.into_result(), Err(BifErr::SystemLimit));
        assert!(matches!(
            take_pending_cold_outcome().as_deref(),
            Some(BifColdOutcome::NotHandled)
        ));
    }

    #[test]
    fn clear_pending_cold_outcome_discards_stale_stash() {
        let _ = take_pending_cold_outcome();
        let ret = decline_call();
        assert!(ret.is_cold_outcome());
        clear_pending_cold_outcome();
        assert!(take_pending_cold_outcome().is_none());
        // Clean call stays a no-op.
        clear_pending_cold_outcome();
        assert!(take_pending_cold_outcome().is_none());
    }
}
