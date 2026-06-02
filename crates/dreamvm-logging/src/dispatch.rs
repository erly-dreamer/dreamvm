//! BIF registry for `dreamvm-logging`, aggregated into the merged dispatch
//! table by `dreamvm` (the same pattern as `dreamvm-bif-lists` /
//! `dreamvm-bif-maps`).
//!
//! ## What lives here (option-a)
//!
//! - `dream_internal:emit_log_event/1` -- the chain-side bridge BIF called by
//!   `dream_log_handler:log/2`.
//! - `error_logger:get_format_depth/0`, `error_logger:limit_term/1` -- pure
//!   accessors needed in non-OTP-path contexts (no `error_logger.beam` on code
//!   path).
//! - `error_logger:*_report/{1,2}`, `*_msg/{1,2}`, `format/2`,
//!   `add_report_handler/{1,2}` -- legacy SASL shims.
//!
//! All `logger:*` chain-bypassing BIFs (log/2,3,4; macro_log/3,4,5; the 8
//! level entry points) are removed (option (a)).

use dreamvm_error::Exception;
use dreamvm_term::Term;

use crate::bifs::{
    bif_dream_internal_emit_log_event_1_inner, bif_error_logger_add_report_handler_1_inner,
    bif_error_logger_add_report_handler_2_inner, bif_error_logger_error_msg_1_inner,
    bif_error_logger_error_msg_2_inner, bif_error_logger_error_report_1_inner,
    bif_error_logger_error_report_2_inner, bif_error_logger_format_2_inner,
    bif_error_logger_get_format_depth_0_inner, bif_error_logger_info_msg_1_inner,
    bif_error_logger_info_msg_2_inner, bif_error_logger_info_report_1_inner,
    bif_error_logger_info_report_2_inner, bif_error_logger_limit_term_1_inner,
    bif_error_logger_warning_msg_1_inner, bif_error_logger_warning_msg_2_inner,
    bif_error_logger_warning_report_1_inner, bif_error_logger_warning_report_2_inner,
};

/// The BIF function-pointer type (mirrors `dreamvm-bif-erlang::BifFn`).
pub type BifFn = fn(args: &[Term]) -> Result<Term, Exception>;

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

fn shim_emit_log_event_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_dream_internal_emit_log_event_1_inner(args[0].clone())
}

fn shim_el_get_format_depth_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    bif_error_logger_get_format_depth_0_inner()
}

fn shim_el_limit_term_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_error_logger_limit_term_1_inner(args[0].clone())
}

fn shim_el_error_report_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_error_logger_error_report_1_inner(args[0].clone())
}

fn shim_el_error_report_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_error_logger_error_report_2_inner(args[0].clone(), args[1].clone())
}

fn shim_el_warning_report_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_error_logger_warning_report_1_inner(args[0].clone())
}

fn shim_el_warning_report_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_error_logger_warning_report_2_inner(args[0].clone(), args[1].clone())
}

fn shim_el_info_report_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_error_logger_info_report_1_inner(args[0].clone())
}

fn shim_el_info_report_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_error_logger_info_report_2_inner(args[0].clone(), args[1].clone())
}

fn shim_el_error_msg_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_error_logger_error_msg_1_inner(args[0].clone())
}

fn shim_el_error_msg_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_error_logger_error_msg_2_inner(args[0].clone(), args[1].clone())
}

fn shim_el_format_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_error_logger_format_2_inner(args[0].clone(), args[1].clone())
}

fn shim_el_warning_msg_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_error_logger_warning_msg_1_inner(args[0].clone())
}

fn shim_el_warning_msg_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_error_logger_warning_msg_2_inner(args[0].clone(), args[1].clone())
}

fn shim_el_info_msg_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_error_logger_info_msg_1_inner(args[0].clone())
}

fn shim_el_info_msg_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_error_logger_info_msg_2_inner(args[0].clone(), args[1].clone())
}

fn shim_el_add_report_handler_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_error_logger_add_report_handler_1_inner(args[0].clone())
}

fn shim_el_add_report_handler_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_error_logger_add_report_handler_2_inner(args[0].clone(), args[1].clone())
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
    // --- dream_internal:emit_log_event/1 ---
    BifEntry {
        module: "dream_internal",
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
    // --- error_logger: SASL report/msg shims ---
    BifEntry {
        module: "error_logger",
        function: "error_report",
        arity: 1,
        cost: 2,
        func: shim_el_error_report_1,
    },
    BifEntry {
        module: "error_logger",
        function: "error_report",
        arity: 2,
        cost: 2,
        func: shim_el_error_report_2,
    },
    BifEntry {
        module: "error_logger",
        function: "warning_report",
        arity: 1,
        cost: 2,
        func: shim_el_warning_report_1,
    },
    BifEntry {
        module: "error_logger",
        function: "warning_report",
        arity: 2,
        cost: 2,
        func: shim_el_warning_report_2,
    },
    BifEntry {
        module: "error_logger",
        function: "info_report",
        arity: 1,
        cost: 2,
        func: shim_el_info_report_1,
    },
    BifEntry {
        module: "error_logger",
        function: "info_report",
        arity: 2,
        cost: 2,
        func: shim_el_info_report_2,
    },
    BifEntry {
        module: "error_logger",
        function: "error_msg",
        arity: 1,
        cost: 2,
        func: shim_el_error_msg_1,
    },
    BifEntry {
        module: "error_logger",
        function: "error_msg",
        arity: 2,
        cost: 2,
        func: shim_el_error_msg_2,
    },
    BifEntry {
        module: "error_logger",
        function: "format",
        arity: 2,
        cost: 2,
        func: shim_el_format_2,
    },
    BifEntry {
        module: "error_logger",
        function: "warning_msg",
        arity: 1,
        cost: 2,
        func: shim_el_warning_msg_1,
    },
    BifEntry {
        module: "error_logger",
        function: "warning_msg",
        arity: 2,
        cost: 2,
        func: shim_el_warning_msg_2,
    },
    BifEntry {
        module: "error_logger",
        function: "info_msg",
        arity: 1,
        cost: 2,
        func: shim_el_info_msg_1,
    },
    BifEntry {
        module: "error_logger",
        function: "info_msg",
        arity: 2,
        cost: 2,
        func: shim_el_info_msg_2,
    },
    BifEntry {
        module: "error_logger",
        function: "add_report_handler",
        arity: 1,
        cost: 2,
        func: shim_el_add_report_handler_1,
    },
    BifEntry {
        module: "error_logger",
        function: "add_report_handler",
        arity: 2,
        cost: 2,
        func: shim_el_add_report_handler_2,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_modules_are_expected() {
        for e in BIF_REGISTRY {
            assert!(
                matches!(e.module, "dream_internal" | "error_logger"),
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
            BIF_REGISTRY.iter().any(|e| e.module == "dream_internal"
                && e.function == "emit_log_event"
                && e.arity == 1),
            "dream_internal:emit_log_event/1 must be in the registry"
        );
    }
}
