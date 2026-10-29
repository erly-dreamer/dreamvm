//! Lexical ownership for one canonical-state native run.
//!
//! The Dispatcher never remains borrowed across a generated call. Each narrow
//! helper takes the one capability and restores it, including during unwind.

use super::*;

/// The original terminal retained until the lexical Dispatcher loan ends.
#[doc(hidden)]
pub enum NativeCanonicalRunOutput {
    /// The process reached its ordinary terminal boundary.
    Finished,
    /// The original scheduler or interpreter owner must settle this effect.
    Pending(InterpError),
}

/// Scalar source and budget receipts exchanged with verified generated code.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct NativeCanonicalRunReceipt {
    /// Original function source ordinal.
    pub source_ordinal: u32,
    /// Canonical debit phase, zero before an unpaid source.
    pub paid_phase: u32,
    /// Original signed remaining reduction budget.
    pub reductions: i32,
    /// Original dispatched source count in the current slot.
    pub instruction_steps: u32,
}

/// The unique Dispatcher capability for one synchronous native run.
///
/// This carries no term bank, return stack, heap root or persistent owner.
/// A machine child receives this same capability, but never a live Rust borrow.
#[doc(hidden)]
pub struct NativeCanonicalRunScope<'scope, 'dispatch, 'ctx, 'heap> {
    dispatcher: Option<&'scope mut Dispatcher<'dispatch, 'ctx, 'heap>>,
    epoch: &'scope std::sync::atomic::AtomicU64,
    expected_epoch: u64,
    output: Option<NativeCanonicalRunOutput>,
    panic: Option<Box<dyn core::any::Any + Send>>,
}

struct DispatcherLoan<'loan, 'scope, 'dispatch, 'ctx, 'heap> {
    seat: &'loan mut Option<&'scope mut Dispatcher<'dispatch, 'ctx, 'heap>>,
    dispatcher: Option<&'scope mut Dispatcher<'dispatch, 'ctx, 'heap>>,
}

impl<'loan, 'scope, 'dispatch, 'ctx, 'heap> DispatcherLoan<'loan, 'scope, 'dispatch, 'ctx, 'heap> {
    fn take(seat: &'loan mut Option<&'scope mut Dispatcher<'dispatch, 'ctx, 'heap>>) -> Option<Self> {
        let dispatcher = seat.take()?;
        Some(Self { seat, dispatcher: Some(dispatcher) })
    }

    fn dispatcher(&mut self) -> &mut Dispatcher<'dispatch, 'ctx, 'heap> {
        self.dispatcher.as_deref_mut().expect("the unique run loan retains its Dispatcher")
    }
}

impl Drop for DispatcherLoan<'_, '_, '_, '_, '_> {
    fn drop(&mut self) {
        let dispatcher = self.dispatcher.take().expect("the run loan returns once");
        assert!(self.seat.replace(dispatcher).is_none(), "the run Dispatcher seat remains vacant");
    }
}

impl<'scope, 'dispatch, 'ctx, 'heap> NativeCanonicalRunScope<'scope, 'dispatch, 'ctx, 'heap> {
    /// Borrow the current Dispatcher for one synchronous selected run.
    #[doc(hidden)]
    pub fn new(
        dispatcher: &'scope mut Dispatcher<'dispatch, 'ctx, 'heap>,
        epoch: &'scope std::sync::atomic::AtomicU64,
        expected_epoch: u64,
    ) -> Result<Self, NativeLocalCallEntryRefusal> {
        use std::sync::atomic::Ordering;
        if !core::ptr::eq(epoch, dispatcher.process.code_load_epoch().as_atomic())
            || epoch.load(Ordering::Acquire) != expected_epoch
            || dispatcher.process.gates.bits() != 0
            || dispatcher.process.native_local_call.active.is_some()
            || dispatcher.proc_ctx.as_deref().is_none_or(|context| {
                context.term_context.is_none() || context.lexical_semantics.is_none()
            })
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(Self { dispatcher: Some(dispatcher), epoch, expected_epoch, output: None, panic: None })
    }

    fn with_dispatcher<R>(&mut self, operation: impl FnOnce(&mut Dispatcher<'dispatch, 'ctx, 'heap>) -> R) -> Option<R> {
        if self.output.is_some() || self.panic.is_some() { return None; }
        let mut loan = DispatcherLoan::take(&mut self.dispatcher)?;
        Some(operation(loan.dispatcher()))
    }

    /// Retain an unwind until the original lender and run have ended.
    ///
    /// # Errors
    /// Returns the original payload if a panic is already retained.
    #[doc(hidden)]
    pub fn retain_framework_panic(
        &mut self, payload: Box<dyn core::any::Any + Send>,
    ) -> Result<(), Box<dyn core::any::Any + Send>> {
        if self.panic.is_some() { return Err(payload); }
        self.panic = Some(payload);
        Ok(())
    }

    /// Return original terminal and panic custody after all machine frames leave.
    #[doc(hidden)]
    pub fn into_output(self) -> (Option<NativeCanonicalRunOutput>, Option<Box<dyn core::any::Any + Send>>) {
        assert!(self.dispatcher.is_some(), "the Dispatcher is restored before run settlement");
        (self.output, self.panic)
    }
}
