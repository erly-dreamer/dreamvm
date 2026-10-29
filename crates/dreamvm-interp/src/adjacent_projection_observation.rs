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
pub fn adjacent_projection_counts() -> (u64, u64, u64, u64) {
    let value = OBSERVATION.get();
    (
        value.ordinary_fields,
        value.native_fields,
        value.native_terminals,
        value.native_stops,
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
pub(super) fn stop_after_field(watched: bool, native: bool) -> bool {
    let mut value = OBSERVATION.get();
    if watched && native && value.force_native_stop {
        value.force_native_stop = false;
        value.native_stops += 1;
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
