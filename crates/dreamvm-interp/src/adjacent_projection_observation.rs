//! Narrow real-source observation for the adjacent projection experiment.

use std::cell::Cell;

#[derive(Clone, Copy, Default)]
struct Observation {
    #[cfg(feature = "adjacent-tuple-projection")]
    source: Option<dreamvm_ir::InstructionSource>,
    #[cfg(feature = "adjacent-tuple-projection")]
    terminal: usize,
    #[cfg(feature = "adjacent-tuple-projection")]
    force_native_stop: bool,
    ordinary_fields: u64,
    native_fields: u64,
    native_terminals: u64,
    native_stops: u64,
    #[cfg(feature = "adjacent-tuple-projection")]
    pending_handoff: Option<(usize, u32, i32, bool)>,
    #[cfg(feature = "adjacent-tuple-projection")]
    starting_receipt: Option<(u32, i32)>,
    verified_handoffs: u64,
}

thread_local! {
    static OBSERVATION: Cell<Observation> = Cell::new(Observation::default());
}

/// Watch one real source and force one native stop after its first field.
#[doc(hidden)]
pub fn observe_adjacent_projection(source: dreamvm_ir::InstructionSource, terminal: usize) {
    #[cfg(not(feature = "adjacent-tuple-projection"))]
    let _ = (source, terminal);
    OBSERVATION.set(Observation {
        #[cfg(feature = "adjacent-tuple-projection")]
        source: Some(source),
        #[cfg(feature = "adjacent-tuple-projection")]
        terminal,
        #[cfg(feature = "adjacent-tuple-projection")]
        force_native_stop: true,
        ..Observation::default()
    });
}

/// Return ordinary fields, native fields, full native terminals and forced stops.
#[doc(hidden)]
pub fn adjacent_projection_counts() -> (u64, u64, u64, u64, u64) {
    let value = OBSERVATION.get();
    (
        value.ordinary_fields,
        value.native_fields,
        value.native_terminals,
        value.native_stops,
        value.verified_handoffs,
    )
}

#[cfg(feature = "adjacent-tuple-projection")]
pub(super) fn matches(module: dreamvm_ir::ModuleSemanticIdentity, start: usize) -> bool {
    OBSERVATION
        .get()
        .source
        .is_some_and(|source| source.function.module == module && source.offset.index() == start)
}

#[cfg(feature = "adjacent-tuple-projection")]
pub(super) fn begin(watched: bool, native: bool, steps: u32, reductions: i32) {
    let mut value = OBSERVATION.get();
    if watched && native && value.force_native_stop {
        value.starting_receipt = Some((steps, reductions));
        OBSERVATION.set(value);
    }
}

#[cfg(feature = "adjacent-tuple-projection")]
pub(super) fn field(watched: bool, native: bool) {
    if watched {
        let mut value = OBSERVATION.get();
        if native {
            value.native_fields += 1;
        } else {
            value.ordinary_fields += 1;
        }
        OBSERVATION.set(value);
    }
}

#[cfg(feature = "adjacent-tuple-projection")]
pub(super) fn stop_after_field(
    watched: bool,
    native: bool,
    next: usize,
    steps: u32,
    reductions: i32,
    published: bool,
) -> bool {
    let mut value = OBSERVATION.get();
    if watched && native && value.force_native_stop {
        value.force_native_stop = false;
        value.native_stops += 1;
        value.pending_handoff = Some((
            next,
            steps,
            reductions,
            published && value.starting_receipt == Some((steps, reductions)),
        ));
        OBSERVATION.set(value);
        true
    } else {
        false
    }
}

#[cfg(feature = "adjacent-tuple-projection")]
pub(super) fn terminal(watched: bool, native: bool, ip: usize) {
    if watched && native {
        let mut value = OBSERVATION.get();
        if ip == value.terminal {
            value.native_terminals += 1;
        }
        OBSERVATION.set(value);
    }
}

#[cfg(feature = "adjacent-tuple-projection")]
pub(super) fn handoff(ip: usize, steps: u32, reductions: i32) {
    let mut value = OBSERVATION.get();
    if let Some((next, expected_steps, expected_reductions, published)) =
        value.pending_handoff.take()
    {
        if value
            .source
            .is_some_and(|source| source.offset.index().checked_add(1) == Some(ip))
            && (ip, steps, reductions) == (next, expected_steps, expected_reductions)
            && published
        {
            value.verified_handoffs += 1;
        }
        OBSERVATION.set(value);
    }
}
