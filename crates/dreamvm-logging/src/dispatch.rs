//! BIF registry for `dreamvm-logging`, aggregated into the merged dispatch
//! table by `dreamvm` (the same pattern as `dreamvm-bif-lists` /
//! `dreamvm-bif-maps`).
//!
//! ## What lives here (option-a)
//!
//! - `dreamvm_internal:emit_log_event/1` -- the chain-side bridge BIF called by
//!   `dreamvm_log_handler:log/2`.
//! - `error_logger:get_format_depth/0`, `error_logger:limit_term/1` -- pure
//!   accessors called by `proc_lib:crash_report` to depth-limit report terms
//!   before formatting. Native is faster and produces identical output.
//!
//! All chain-bypassing BIFs are removed:
//!
//! - `logger:*` (log/2,3,4; macro_log/3,4,5; the 8 level entry points; handler
//!   / config management).
//! - `error_logger:*` legacy SASL shims (`*_report/{1,2}`, `*_msg/{1,2}`,
//!   `format/2`, `add_report_handler/{1,2}`).
//!
//! `error_logger.beam`'s user-module body forwards all of these to
//! `logger:log/3`, so the full handler chain fires for user-installed
//! handlers (Phoenix `LoggerJSON`, Elixir `:logger_std_h`, etc.).

use dreamvm_term::Term;

use crate::bifs::{
    bif_dreamvm_internal_emit_log_event_1_inner, bif_error_logger_get_format_depth_0_inner,
    bif_error_logger_limit_term_1_inner, bif_error_logger_warning_map_0_inner,
};

/// The BIF function-pointer type (mirrors `dreamvm-bif-erlang::BifFn`).
pub use dreamvm_error::BifFn;

/// One registry entry: MFA identity, reduction cost, and the shim pointer.
pub struct BifEntry {
    /// The Erlang module.
    pub module: &'static str,
    /// The function name.
    pub function: &'static str,
    /// The arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    pub cost: u32,
    /// The BIF body function pointer (via per-arity shim).
    pub func: BifFn,
}

// ---------------------------------------------------------------------------
// Per-arity shims
// ---------------------------------------------------------------------------

fn shim_emit_log_event_1(args: &[Term]) -> dreamvm_error::NativeOutcome {
    debug_assert_eq!(args.len(), 1);
    match bif_dreamvm_internal_emit_log_event_1_inner(args[0].clone()) {
        Ok(__t) => dreamvm_error::NativeOutcome::Return(__t),
        Err(__e) => dreamvm_error::NativeOutcome::Except(__e),
    }
}

fn shim_el_get_format_depth_0(args: &[Term]) -> dreamvm_error::NativeOutcome {
    debug_assert_eq!(args.len(), 0);
    match bif_error_logger_get_format_depth_0_inner() {
        Ok(__t) => dreamvm_error::NativeOutcome::Return(__t),
        Err(__e) => dreamvm_error::NativeOutcome::Except(__e),
    }
}

fn shim_el_limit_term_1(args: &[Term]) -> dreamvm_error::NativeOutcome {
    debug_assert_eq!(args.len(), 1);
    match bif_error_logger_limit_term_1_inner(args[0].clone()) {
        Ok(__t) => dreamvm_error::NativeOutcome::Return(__t),
        Err(__e) => dreamvm_error::NativeOutcome::Except(__e),
    }
}

fn shim_el_warning_map_0(args: &[Term]) -> dreamvm_error::NativeOutcome {
    debug_assert_eq!(args.len(), 0);
    match bif_error_logger_warning_map_0_inner() {
        Ok(__t) => dreamvm_error::NativeOutcome::Return(__t),
        Err(__e) => dreamvm_error::NativeOutcome::Except(__e),
    }
}

// ---------------------------------------------------------------------------
// BIF_REGISTRY
// ---------------------------------------------------------------------------

/// The `dreamvm-logging` BIF registry.
///
/// Aggregated by `dreamvm::build_bif_table`. See module docs for the full
/// rationale (option (a)): all `logger:*` chain-bypassing BIFs are removed;
/// `error_logger:*` SASL shims remain.
pub static BIF_REGISTRY: &[BifEntry] = &[
    // --- dreamvm_internal:emit_log_event/1 ---
    BifEntry {
        module: "dreamvm_internal",
        function: "emit_log_event",
        arity: 1,
        cost: 2,
        func: shim_emit_log_event_1,
    },
    // --- error_logger: pure accessors ---
    BifEntry {
        module: "error_logger",
        function: "get_format_depth",
        arity: 0,
        cost: 1,
        func: shim_el_get_format_depth_0,
    },
    BifEntry {
        module: "error_logger",
        function: "limit_term",
        arity: 1,
        cost: 1,
        func: shim_el_limit_term_1,
    },
    BifEntry {
        module: "error_logger",
        function: "warning_map",
        arity: 0,
        cost: 1,
        func: shim_el_warning_map_0,
    },
    // --- error_logger: chain-bypassing SASL shims DROPPED (option (a)
    // extension; see bifs.rs for the rationale). error_logger.beam's
    // user-module body forwards everything to logger:log/3.
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_modules_are_expected() {
        for e in BIF_REGISTRY {
            assert!(
                matches!(e.module, "dreamvm_internal" | "error_logger"),
                "unexpected module {}:{}/{}",
                e.module,
                e.function,
                e.arity
            );
        }
    }

    #[test]
    fn registry_has_no_duplicate_mfa() {
        let mut seen = std::collections::HashSet::new();
        for e in BIF_REGISTRY {
            assert!(
                seen.insert((e.module, e.function, e.arity)),
                "duplicate MFA {}:{}/{}",
                e.module,
                e.function,
                e.arity
            );
        }
    }

    #[test]
    fn emit_log_event_is_registered() {
        assert!(
            BIF_REGISTRY.iter().any(|e| e.module == "dreamvm_internal"
                && e.function == "emit_log_event"
                && e.arity == 1),
            "dreamvm_internal:emit_log_event/1 must be in the registry"
        );
    }
}
