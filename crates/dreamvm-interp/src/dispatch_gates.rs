//! The per-instruction obligations of the dispatch loop, kept behind one word.
//!
//! Before an instruction runs, the loop used to test about fifteen process
//! fields: a pending code-mutation retirement, a native return trace, a
//! completed or admitted call, a paid call source, a stateless BIF holder,
//! native call state, a saved-call refresh, a debugger context. Nearly all are
//! empty nearly always. [`DispatchGates`] owns the fields that gate the loop
//! and maintains one summary word, so the loop tests the word once and runs
//! the full checks only when it is nonzero.
//!
//! A bit is a hint that its condition may hold. It is set by the only code
//! that can make the condition true: a mutable accessor here, or a `note_*`
//! call beside the few sites that publish state this module does not own. The
//! loop refreshes the word from the live state before every slow iteration, so
//! a bit that is set too long costs one slow iteration, and a bit that is not
//! set when its condition holds is a bug that debug builds assert on at the
//! top of every fast iteration.

use super::*;

pub(crate) const RETIREMENT: u32 = 1 << 0;
pub(crate) const NATIVE_RETURN_TRACE: u32 = 1 << 1;
pub(crate) const COMPLETED_CALL_TRACE: u32 = 1 << 2;
pub(crate) const ADMITTED_ENTRY: u32 = 1 << 3;
pub(crate) const PAID_CALL_SOURCE: u32 = 1 << 4;
pub(crate) const TRACE_PATTERN: u32 = 1 << 5;
pub(crate) const NATIVE_STATE: u32 = 1 << 6;
pub(crate) const STATELESS_HOLDER: u32 = 1 << 7;
pub(crate) const SAVED_CALL_REFRESH: u32 = 1 << 8;
pub(crate) const DEBUGGER: u32 = 1 << 9;

/// The gated fields, taken apart for owner transfer and put back together.
pub(crate) struct DispatchGateParts {
    pub(crate) debugger_x_context: Option<SavedDebuggerXContext>,
    pub(crate) paid_call_source: Option<PaidCallSource>,
    pub(crate) admitted_beam_call_entry: Option<AdmittedBeamCallEntry>,
    pub(crate) resident_code_mutation_retirement: Option<ResidentCodeMutationRetirementOwner>,
    pub(crate) selected_completed_call_trace_entry: Option<SelectedCompletedCallTraceEntry>,
    pub(crate) resident_stateless_bif: Option<ResidentStatelessBifOwner>,
    pub(crate) saved_call_refresh_pending: bool,
}

#[derive(Default)]
struct DispatchGatesCold {
    selected_completed_call_trace_entry: Option<SelectedCompletedCallTraceEntry>,
    admitted_beam_call_entry: Option<AdmittedBeamCallEntry>,
    paid_call_source: Option<PaidCallSource>,
    debugger_x_context: Option<SavedDebuggerXContext>,
}

#[derive(Default)]
pub(crate) struct DispatchGates {
    bits: u32,
    // A self mutation exhausts its original scheduling route at the next
    // call/receive checkpoint, not at an implementation service replay.
    saved_call_refresh_pending: bool,
    resident_code_mutation_retirement: Option<ResidentCodeMutationRetirementOwner>,
    /// Complete ordered argument and terminal holder for selected stateless
    /// BIF dispatch.
    resident_stateless_bif: Option<ResidentStatelessBifOwner>,
    cold: Option<Box<[DispatchGatesCold; 1]>>,
}

macro_rules! gated_inline_option {
    ($($field:ident: $ty:ty => $bit:expr, $mutable:ident;)*) => {
        impl DispatchGates {
            $(
                #[inline]
                pub(crate) fn $field(&self) -> &Option<$ty> {
                    &self.$field
                }

                /// Exclusive access. The gate is raised before the caller can
                /// make the option `Some`.
                #[inline]
                pub(crate) fn $mutable(&mut self) -> &mut Option<$ty> {
                    self.bits |= $bit;
                    &mut self.$field
                }
            )*
        }
    };
}

macro_rules! gated_cold_option {
    ($($field:ident: $ty:ty => $bit:expr, $mutable:ident;)*) => {
        impl DispatchGates {
            $(
                #[inline]
                pub(crate) fn $field(&self) -> &Option<$ty> {
                    match self.cold.as_ref() {
                        Some(cold) => &cold[0].$field,
                        None => const { &None },
                    }
                }

                /// Exclusive access. The gate is raised before the caller can
                /// make the option `Some`.
                #[inline]
                pub(crate) fn $mutable(&mut self) -> &mut Option<$ty> {
                    self.bits |= $bit;
                    &mut self
                        .cold
                        .get_or_insert_with(|| Box::new([DispatchGatesCold::default()]))[0]
                        .$field
                }
            )*
        }
    };
}

gated_inline_option! {
    resident_code_mutation_retirement: ResidentCodeMutationRetirementOwner => RETIREMENT,
        resident_code_mutation_retirement_mut;
    resident_stateless_bif: ResidentStatelessBifOwner => STATELESS_HOLDER,
        resident_stateless_bif_mut;
}

gated_cold_option! {
    selected_completed_call_trace_entry: SelectedCompletedCallTraceEntry => COMPLETED_CALL_TRACE,
        selected_completed_call_trace_entry_mut;
    admitted_beam_call_entry: AdmittedBeamCallEntry => ADMITTED_ENTRY,
        admitted_beam_call_entry_mut;
    paid_call_source: PaidCallSource => PAID_CALL_SOURCE,
        paid_call_source_mut;
    debugger_x_context: SavedDebuggerXContext => DEBUGGER,
        debugger_x_context_mut;
}

impl DispatchGates {
    pub(crate) fn into_parts(self) -> DispatchGateParts {
        let (
            debugger_x_context,
            paid_call_source,
            admitted_beam_call_entry,
            selected_completed_call_trace_entry,
        ) = match self.cold {
            Some(cold) => {
                let [cold] = *cold;
                (
                    cold.debugger_x_context,
                    cold.paid_call_source,
                    cold.admitted_beam_call_entry,
                    cold.selected_completed_call_trace_entry,
                )
            }
            None => (None, None, None, None),
        };
        DispatchGateParts {
            debugger_x_context,
            paid_call_source,
            admitted_beam_call_entry,
            resident_code_mutation_retirement: self.resident_code_mutation_retirement,
            selected_completed_call_trace_entry,
            resident_stateless_bif: self.resident_stateless_bif,
            saved_call_refresh_pending: self.saved_call_refresh_pending,
        }
    }

    /// Reassemble the gated fields. The summary is rebuilt from them, so a
    /// condition that held before a transfer still holds after it.
    pub(crate) fn from_parts(parts: DispatchGateParts) -> Self {
        let cold = if parts.debugger_x_context.is_some()
            || parts.paid_call_source.is_some()
            || parts.admitted_beam_call_entry.is_some()
            || parts.selected_completed_call_trace_entry.is_some()
        {
            Some(Box::new([DispatchGatesCold {
                debugger_x_context: parts.debugger_x_context,
                paid_call_source: parts.paid_call_source,
                admitted_beam_call_entry: parts.admitted_beam_call_entry,
                selected_completed_call_trace_entry: parts.selected_completed_call_trace_entry,
            }]))
        } else {
            None
        };
        let mut gates = Self {
            bits: 0,
            saved_call_refresh_pending: parts.saved_call_refresh_pending,
            resident_code_mutation_retirement: parts.resident_code_mutation_retirement,
            resident_stateless_bif: parts.resident_stateless_bif,
            cold,
        };
        gates.bits = gates.owned_bits();
        gates
    }

    #[inline(always)]
    pub(crate) fn bits(&self) -> u32 {
        self.bits
    }

    /// Consume the original call receipt without raising an empty obligation.
    #[inline]
    pub(crate) fn clear_paid_call_source(&mut self) {
        if let Some(cold) = self.cold.as_mut() {
            cold[0].paid_call_source = None;
        }
        self.bits &= !PAID_CALL_SOURCE;
    }

    #[inline]
    pub(crate) fn saved_call_refresh_pending(&self) -> bool {
        self.saved_call_refresh_pending
    }

    #[inline]
    pub(crate) fn set_saved_call_refresh_pending(&mut self, pending: bool) {
        self.bits |= SAVED_CALL_REFRESH;
        self.saved_call_refresh_pending = pending;
    }

    /// Clear the deferred refresh and report whether it was pending. Clearing
    /// leaves the gate raised until the next refresh, which only costs one
    /// slow iteration.
    #[inline]
    pub(crate) fn take_saved_call_refresh_pending(&mut self) -> bool {
        std::mem::take(&mut self.saved_call_refresh_pending)
    }

    /// Lend the retirement slot to a call that may fill it. The caller pairs
    /// this with [`Self::settle_retirement_gate`] once the borrow has ended, so
    /// a call that leaves it empty does not cost the next instruction a slow
    /// iteration.
    #[inline]
    pub(crate) fn lend_resident_code_mutation_retirement(
        &mut self,
    ) -> &mut Option<ResidentCodeMutationRetirementOwner> {
        &mut self.resident_code_mutation_retirement
    }

    #[inline]
    pub(crate) fn settle_retirement_gate(&mut self) {
        if self.resident_code_mutation_retirement.is_some() {
            self.bits |= RETIREMENT;
        }
    }

    /// Clear the stopped debugger view. It is empty unless a stop published
    /// one, so the common case is one bit test.
    #[inline(always)]
    pub(crate) fn expire_debugger_x_context(&mut self) {
        if self.bits & DEBUGGER != 0
            && let Some(cold) = self.cold.as_mut()
        {
            cold[0].debugger_x_context = None;
        }
    }

    /// A return-trace mark with a native origin was published.
    #[inline]
    pub(crate) fn note_native_return_trace(&mut self) {
        self.bits |= NATIVE_RETURN_TRACE;
    }

    /// A selected trace-pattern compile holder was published.
    #[inline]
    pub(crate) fn note_trace_pattern(&mut self) {
        self.bits |= TRACE_PATTERN;
    }

    /// Native local-call state was published.
    #[inline]
    pub(crate) fn note_native_state(&mut self) {
        self.bits |= NATIVE_STATE;
    }

    /// Replace the summary with the exact conditions of the live state.
    #[inline]
    pub(crate) fn set_bits(&mut self, bits: u32) {
        self.bits = bits;
    }

    /// The conditions the gated fields hold now. The containers this module
    /// does not own contribute through the caller.
    pub(crate) fn owned_bits(&self) -> u32 {
        let mut bits = 0;
        if self.resident_code_mutation_retirement.is_some() {
            bits |= RETIREMENT;
        }
        if let Some(cold) = self.cold.as_ref() {
            let cold = &cold[0];
            if cold.selected_completed_call_trace_entry.is_some() {
                bits |= COMPLETED_CALL_TRACE;
            }
            if cold.admitted_beam_call_entry.is_some() {
                bits |= ADMITTED_ENTRY;
            }
            if cold.paid_call_source.is_some() {
                bits |= PAID_CALL_SOURCE;
            }
            if cold.debugger_x_context.is_some() {
                bits |= DEBUGGER;
            }
        }
        if self.resident_stateless_bif.is_some() {
            bits |= STATELESS_HOLDER;
        }
        if self.saved_call_refresh_pending {
            bits |= SAVED_CALL_REFRESH;
        }
        bits
    }

    /// The tripwire for a field added to the process: every gated field is
    /// named here, with the roots contract of the ones that carry one.
    pub(crate) fn assert_detached_root_contracts(&self) {
        let Self {
            bits: _bits,
            saved_call_refresh_pending: _pending,
            resident_code_mutation_retirement: _retirement,
            resident_stateless_bif: _stateless,
            cold,
        } = self;
        if let Some(cold) = cold.as_ref() {
            let DispatchGatesCold {
                selected_completed_call_trace_entry: _completed,
                admitted_beam_call_entry,
                paid_call_source,
                debugger_x_context,
            } = &cold[0];
            if let Some(entry) = admitted_beam_call_entry {
                entry.assert_detached_root_contract();
            }
            if let Some(source) = paid_call_source {
                source.assert_detached_root_contract();
            }
            if let Some(context) = debugger_x_context {
                context.assert_detached_root_contract();
            }
        }
    }
}

impl ProcessImpl {
    /// Every condition the dispatch loop's slow prologue acts on, read from
    /// the live state.
    pub(crate) fn dispatch_obligations(&self) -> u32 {
        let mut bits = self.gates.owned_bits();
        let native_return_trace = (self.native_local_call.native_return_trace_frames != 0)
            || self
                .selected_call_trace
                .as_ref()
                .and_then(|holder| holder.armed_return_trace.as_ref())
                .and_then(|attachment| attachment.trace.as_ref())
                .is_some_and(|mark| mark.native_origin.is_some());
        if native_return_trace {
            bits |= NATIVE_RETURN_TRACE;
        }
        if self.selected_trace_pattern_compile.is_some() {
            bits |= TRACE_PATTERN;
        }
        if self.has_native_call_state() {
            bits |= NATIVE_STATE;
        }
        bits
    }

    /// Replace the summary word with the live conditions and return it.
    pub(crate) fn refresh_dispatch_obligations(&mut self) -> u32 {
        let bits = self.dispatch_obligations();
        self.gates.set_bits(bits);
        bits
    }
}
