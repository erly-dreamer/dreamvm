//! BIF registry for `dreamvm-logging`, aggregated into the merged dispatch
//! table by `dreamvm` (the same pattern as `dreamvm-bif-lists` /
//! `dreamvm-bif-maps`).
//!
//! Each entry's `func` is a thin `&[Term]` shim over the `#[bif]`-generated
//! `_inner` body in `crate::bifs`. The reduction cost is carried in
//! [`BifEntry::cost`] and applied by the interpreter dispatch loop.

use dreamvm_error::Exception;
use dreamvm_term::Term;

use crate::bifs::{
    bif_error_logger_add_report_handler_1_inner, bif_error_logger_add_report_handler_2_inner,
    bif_error_logger_error_msg_1_inner, bif_error_logger_error_msg_2_inner,
    bif_error_logger_error_report_1_inner, bif_error_logger_error_report_2_inner,
    bif_error_logger_format_2_inner, bif_error_logger_get_format_depth_0_inner,
    bif_error_logger_info_msg_1_inner, bif_error_logger_info_msg_2_inner,
    bif_error_logger_info_report_1_inner, bif_error_logger_info_report_2_inner,
    bif_error_logger_warning_msg_1_inner, bif_error_logger_warning_msg_2_inner,
    bif_error_logger_warning_report_1_inner, bif_error_logger_warning_report_2_inner,
    bif_logger_add_handler_3_inner, bif_logger_add_primary_filter_2_inner,
    bif_logger_alert_1_inner, bif_logger_alert_2_inner, bif_logger_alert_3_inner,
    bif_logger_allow_2_inner, bif_logger_critical_1_inner, bif_logger_critical_2_inner,
    bif_logger_critical_3_inner, bif_logger_debug_1_inner, bif_logger_debug_2_inner,
    bif_logger_debug_3_inner, bif_logger_emergency_1_inner, bif_logger_emergency_2_inner,
    bif_logger_emergency_3_inner, bif_logger_error_1_inner, bif_logger_error_2_inner,
    bif_logger_error_3_inner, bif_logger_format_report_1_inner,
    bif_logger_formatter_check_config_1_inner, bif_logger_get_config_0_inner,
    bif_logger_get_handler_config_1_inner, bif_logger_get_primary_config_0_inner,
    bif_logger_get_process_metadata_0_inner, bif_logger_info_1_inner, bif_logger_info_2_inner,
    bif_logger_info_3_inner, bif_logger_log_2_inner, bif_logger_log_3_inner,
    bif_logger_log_4_inner, bif_logger_macro_log_3_inner, bif_logger_macro_log_4_inner,
    bif_logger_macro_log_5_inner, bif_logger_notice_1_inner, bif_logger_notice_2_inner,
    bif_logger_notice_3_inner, bif_logger_remove_handler_1_inner,
    bif_logger_remove_primary_filter_1_inner, bif_logger_set_application_level_2_inner,
    bif_logger_set_module_level_2_inner, bif_logger_set_primary_config_1_inner,
    bif_logger_set_primary_config_2_inner, bif_logger_set_process_metadata_1_inner,
    bif_logger_unset_process_metadata_0_inner, bif_logger_update_primary_config_1_inner,
    bif_logger_update_process_metadata_1_inner, bif_logger_warning_1_inner,
    bif_logger_warning_2_inner, bif_logger_warning_3_inner,
};

/// The BIF function-pointer type (mirrors `dreamvm-bif-erlang::BifFn`).
pub type BifFn = fn(args: &[Term]) -> Result<Term, Exception>;

/// One registry entry: MFA identity, reduction cost, and the shim pointer.
pub struct BifEntry {
    /// The Erlang module (`"logger"` or `"error_logger"`).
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

macro_rules! shim0 {
    ($name:ident, $inner:path) => {
        fn $name(args: &[Term]) -> Result<Term, Exception> {
            debug_assert_eq!(args.len(), 0);
            $inner()
        }
    };
}
macro_rules! shim1 {
    ($name:ident, $inner:path) => {
        fn $name(args: &[Term]) -> Result<Term, Exception> {
            debug_assert_eq!(args.len(), 1);
            $inner(args[0].clone())
        }
    };
}
macro_rules! shim2 {
    ($name:ident, $inner:path) => {
        fn $name(args: &[Term]) -> Result<Term, Exception> {
            debug_assert_eq!(args.len(), 2);
            $inner(args[0].clone(), args[1].clone())
        }
    };
}
macro_rules! shim3 {
    ($name:ident, $inner:path) => {
        fn $name(args: &[Term]) -> Result<Term, Exception> {
            debug_assert_eq!(args.len(), 3);
            $inner(args[0].clone(), args[1].clone(), args[2].clone())
        }
    };
}
macro_rules! shim4 {
    ($name:ident, $inner:path) => {
        fn $name(args: &[Term]) -> Result<Term, Exception> {
            debug_assert_eq!(args.len(), 4);
            $inner(
                args[0].clone(),
                args[1].clone(),
                args[2].clone(),
                args[3].clone(),
            )
        }
    };
}
macro_rules! shim5 {
    ($name:ident, $inner:path) => {
        fn $name(args: &[Term]) -> Result<Term, Exception> {
            debug_assert_eq!(args.len(), 5);
            $inner(
                args[0].clone(),
                args[1].clone(),
                args[2].clone(),
                args[3].clone(),
                args[4].clone(),
            )
        }
    };
}

// logger:allow / macro_log / log
shim2!(shim_allow_2, bif_logger_allow_2_inner);
shim3!(shim_macro_log_3, bif_logger_macro_log_3_inner);
shim4!(shim_macro_log_4, bif_logger_macro_log_4_inner);
shim5!(shim_macro_log_5, bif_logger_macro_log_5_inner);
shim2!(shim_log_2, bif_logger_log_2_inner);
shim3!(shim_log_3, bif_logger_log_3_inner);
shim4!(shim_log_4, bif_logger_log_4_inner);

// logger level entry points (/1,/2,/3 each)
shim1!(shim_emergency_1, bif_logger_emergency_1_inner);
shim2!(shim_emergency_2, bif_logger_emergency_2_inner);
shim3!(shim_emergency_3, bif_logger_emergency_3_inner);
shim1!(shim_alert_1, bif_logger_alert_1_inner);
shim2!(shim_alert_2, bif_logger_alert_2_inner);
shim3!(shim_alert_3, bif_logger_alert_3_inner);
shim1!(shim_critical_1, bif_logger_critical_1_inner);
shim2!(shim_critical_2, bif_logger_critical_2_inner);
shim3!(shim_critical_3, bif_logger_critical_3_inner);
shim1!(shim_error_1, bif_logger_error_1_inner);
shim2!(shim_error_2, bif_logger_error_2_inner);
shim3!(shim_error_3, bif_logger_error_3_inner);
shim1!(shim_warning_1, bif_logger_warning_1_inner);
shim2!(shim_warning_2, bif_logger_warning_2_inner);
shim3!(shim_warning_3, bif_logger_warning_3_inner);
shim1!(shim_notice_1, bif_logger_notice_1_inner);
shim2!(shim_notice_2, bif_logger_notice_2_inner);
shim3!(shim_notice_3, bif_logger_notice_3_inner);
shim1!(shim_info_1, bif_logger_info_1_inner);
shim2!(shim_info_2, bif_logger_info_2_inner);
shim3!(shim_info_3, bif_logger_info_3_inner);
shim1!(shim_debug_1, bif_logger_debug_1_inner);
shim2!(shim_debug_2, bif_logger_debug_2_inner);
shim3!(shim_debug_3, bif_logger_debug_3_inner);

// logger config + metadata + format_report
shim2!(shim_set_module_level_2, bif_logger_set_module_level_2_inner);
shim1!(
    shim_set_process_metadata_1,
    bif_logger_set_process_metadata_1_inner
);
shim0!(
    shim_get_process_metadata_0,
    bif_logger_get_process_metadata_0_inner
);
shim1!(
    shim_update_process_metadata_1,
    bif_logger_update_process_metadata_1_inner
);
shim0!(
    shim_unset_process_metadata_0,
    bif_logger_unset_process_metadata_0_inner
);
shim1!(shim_format_report_1, bif_logger_format_report_1_inner);

// logger config + handler MFAs (Elixir Logger.App boot path)
shim0!(
    shim_get_primary_config_0,
    bif_logger_get_primary_config_0_inner
);
shim0!(shim_get_config_0, bif_logger_get_config_0_inner);
shim2!(
    shim_set_primary_config_2,
    bif_logger_set_primary_config_2_inner
);
shim1!(
    shim_set_primary_config_1,
    bif_logger_set_primary_config_1_inner
);
shim1!(
    shim_update_primary_config_1,
    bif_logger_update_primary_config_1_inner
);
shim2!(
    shim_add_primary_filter_2,
    bif_logger_add_primary_filter_2_inner
);
shim1!(
    shim_remove_primary_filter_1,
    bif_logger_remove_primary_filter_1_inner
);
shim1!(
    shim_logger_formatter_check_config_1,
    bif_logger_formatter_check_config_1_inner
);
shim3!(shim_add_handler_3, bif_logger_add_handler_3_inner);
shim1!(shim_remove_handler_1, bif_logger_remove_handler_1_inner);
shim1!(
    shim_get_handler_config_1,
    bif_logger_get_handler_config_1_inner
);
shim2!(
    shim_set_application_level_2,
    bif_logger_set_application_level_2_inner
);

// error_logger:* shims
shim1!(
    shim_el_error_report_1,
    bif_error_logger_error_report_1_inner
);
shim2!(
    shim_el_error_report_2,
    bif_error_logger_error_report_2_inner
);
shim1!(
    shim_el_warning_report_1,
    bif_error_logger_warning_report_1_inner
);
shim2!(
    shim_el_warning_report_2,
    bif_error_logger_warning_report_2_inner
);
shim1!(shim_el_info_report_1, bif_error_logger_info_report_1_inner);
shim2!(shim_el_info_report_2, bif_error_logger_info_report_2_inner);
shim1!(shim_el_error_msg_1, bif_error_logger_error_msg_1_inner);
shim2!(shim_el_error_msg_2, bif_error_logger_error_msg_2_inner);
shim2!(shim_el_format_2, bif_error_logger_format_2_inner);
shim1!(shim_el_warning_msg_1, bif_error_logger_warning_msg_1_inner);
shim2!(shim_el_warning_msg_2, bif_error_logger_warning_msg_2_inner);
shim1!(shim_el_info_msg_1, bif_error_logger_info_msg_1_inner);
shim2!(shim_el_info_msg_2, bif_error_logger_info_msg_2_inner);
shim0!(
    shim_el_get_format_depth_0,
    bif_error_logger_get_format_depth_0_inner
);
shim1!(
    shim_el_add_report_handler_1,
    bif_error_logger_add_report_handler_1_inner
);
shim2!(
    shim_el_add_report_handler_2,
    bif_error_logger_add_report_handler_2_inner
);

// ---------------------------------------------------------------------------
// BIF_REGISTRY
// ---------------------------------------------------------------------------

/// The `logger:*` + `error_logger:*` BIF registry.
///
/// Aggregated by `dreamvm::build_bif_table`. Replaces the v0.4 no-op stubs that
/// lived in `dreamvm-bif-erlang::logger_stub` (which is removed in B3).
pub static BIF_REGISTRY: &[BifEntry] = &[
    // --- logger: gate + macro_log + log ---
    BifEntry {
        module: "logger",
        function: "allow",
        arity: 2,
        cost: 1,
        func: shim_allow_2,
    },
    BifEntry {
        module: "logger",
        function: "macro_log",
        arity: 3,
        cost: 1,
        func: shim_macro_log_3,
    },
    BifEntry {
        module: "logger",
        function: "macro_log",
        arity: 4,
        cost: 1,
        func: shim_macro_log_4,
    },
    BifEntry {
        module: "logger",
        function: "macro_log",
        arity: 5,
        cost: 1,
        func: shim_macro_log_5,
    },
    BifEntry {
        module: "logger",
        function: "log",
        arity: 2,
        cost: 1,
        func: shim_log_2,
    },
    BifEntry {
        module: "logger",
        function: "log",
        arity: 3,
        cost: 1,
        func: shim_log_3,
    },
    BifEntry {
        module: "logger",
        function: "log",
        arity: 4,
        cost: 1,
        func: shim_log_4,
    },
    // --- logger: the 8 level entry points (/1,/2,/3) ---
    BifEntry {
        module: "logger",
        function: "emergency",
        arity: 1,
        cost: 1,
        func: shim_emergency_1,
    },
    BifEntry {
        module: "logger",
        function: "emergency",
        arity: 2,
        cost: 1,
        func: shim_emergency_2,
    },
    BifEntry {
        module: "logger",
        function: "emergency",
        arity: 3,
        cost: 1,
        func: shim_emergency_3,
    },
    BifEntry {
        module: "logger",
        function: "alert",
        arity: 1,
        cost: 1,
        func: shim_alert_1,
    },
    BifEntry {
        module: "logger",
        function: "alert",
        arity: 2,
        cost: 1,
        func: shim_alert_2,
    },
    BifEntry {
        module: "logger",
        function: "alert",
        arity: 3,
        cost: 1,
        func: shim_alert_3,
    },
    BifEntry {
        module: "logger",
        function: "critical",
        arity: 1,
        cost: 1,
        func: shim_critical_1,
    },
    BifEntry {
        module: "logger",
        function: "critical",
        arity: 2,
        cost: 1,
        func: shim_critical_2,
    },
    BifEntry {
        module: "logger",
        function: "critical",
        arity: 3,
        cost: 1,
        func: shim_critical_3,
    },
    BifEntry {
        module: "logger",
        function: "error",
        arity: 1,
        cost: 1,
        func: shim_error_1,
    },
    BifEntry {
        module: "logger",
        function: "error",
        arity: 2,
        cost: 1,
        func: shim_error_2,
    },
    BifEntry {
        module: "logger",
        function: "error",
        arity: 3,
        cost: 1,
        func: shim_error_3,
    },
    BifEntry {
        module: "logger",
        function: "warning",
        arity: 1,
        cost: 1,
        func: shim_warning_1,
    },
    BifEntry {
        module: "logger",
        function: "warning",
        arity: 2,
        cost: 1,
        func: shim_warning_2,
    },
    BifEntry {
        module: "logger",
        function: "warning",
        arity: 3,
        cost: 1,
        func: shim_warning_3,
    },
    BifEntry {
        module: "logger",
        function: "notice",
        arity: 1,
        cost: 1,
        func: shim_notice_1,
    },
    BifEntry {
        module: "logger",
        function: "notice",
        arity: 2,
        cost: 1,
        func: shim_notice_2,
    },
    BifEntry {
        module: "logger",
        function: "notice",
        arity: 3,
        cost: 1,
        func: shim_notice_3,
    },
    BifEntry {
        module: "logger",
        function: "info",
        arity: 1,
        cost: 1,
        func: shim_info_1,
    },
    BifEntry {
        module: "logger",
        function: "info",
        arity: 2,
        cost: 1,
        func: shim_info_2,
    },
    BifEntry {
        module: "logger",
        function: "info",
        arity: 3,
        cost: 1,
        func: shim_info_3,
    },
    BifEntry {
        module: "logger",
        function: "debug",
        arity: 1,
        cost: 1,
        func: shim_debug_1,
    },
    BifEntry {
        module: "logger",
        function: "debug",
        arity: 2,
        cost: 1,
        func: shim_debug_2,
    },
    BifEntry {
        module: "logger",
        function: "debug",
        arity: 3,
        cost: 1,
        func: shim_debug_3,
    },
    // --- logger: config + metadata + format_report ---
    BifEntry {
        module: "logger",
        function: "set_module_level",
        arity: 2,
        cost: 1,
        func: shim_set_module_level_2,
    },
    BifEntry {
        module: "logger",
        function: "set_process_metadata",
        arity: 1,
        cost: 1,
        func: shim_set_process_metadata_1,
    },
    BifEntry {
        module: "logger",
        function: "get_process_metadata",
        arity: 0,
        cost: 1,
        func: shim_get_process_metadata_0,
    },
    BifEntry {
        module: "logger",
        function: "update_process_metadata",
        arity: 1,
        cost: 1,
        func: shim_update_process_metadata_1,
    },
    BifEntry {
        module: "logger",
        function: "unset_process_metadata",
        arity: 0,
        cost: 1,
        func: shim_unset_process_metadata_0,
    },
    BifEntry {
        module: "logger",
        function: "format_report",
        arity: 1,
        cost: 2,
        func: shim_format_report_1,
    },
    // --- logger: config + handler MFAs (Elixir Logger.App boot path) ---
    BifEntry {
        module: "logger",
        function: "get_primary_config",
        arity: 0,
        cost: 1,
        func: shim_get_primary_config_0,
    },
    BifEntry {
        module: "logger",
        function: "get_config",
        arity: 0,
        cost: 2,
        func: shim_get_config_0,
    },
    BifEntry {
        module: "logger",
        function: "set_primary_config",
        arity: 2,
        cost: 1,
        func: shim_set_primary_config_2,
    },
    BifEntry {
        module: "logger",
        function: "set_primary_config",
        arity: 1,
        cost: 1,
        func: shim_set_primary_config_1,
    },
    BifEntry {
        module: "logger",
        function: "update_primary_config",
        arity: 1,
        cost: 1,
        func: shim_update_primary_config_1,
    },
    BifEntry {
        module: "logger",
        function: "add_primary_filter",
        arity: 2,
        cost: 1,
        func: shim_add_primary_filter_2,
    },
    BifEntry {
        module: "logger",
        function: "remove_primary_filter",
        arity: 1,
        cost: 1,
        func: shim_remove_primary_filter_1,
    },
    BifEntry {
        module: "logger_formatter",
        function: "check_config",
        arity: 1,
        cost: 1,
        func: shim_logger_formatter_check_config_1,
    },
    BifEntry {
        module: "logger",
        function: "add_handler",
        arity: 3,
        cost: 2,
        func: shim_add_handler_3,
    },
    BifEntry {
        module: "logger",
        function: "remove_handler",
        arity: 1,
        cost: 1,
        func: shim_remove_handler_1,
    },
    BifEntry {
        module: "logger",
        function: "get_handler_config",
        arity: 1,
        cost: 1,
        func: shim_get_handler_config_1,
    },
    BifEntry {
        module: "logger",
        function: "set_application_level",
        arity: 2,
        cost: 1,
        func: shim_set_application_level_2,
    },
    // --- error_logger: legacy report/msg shims ---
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
        function: "get_format_depth",
        arity: 0,
        cost: 1,
        func: shim_el_get_format_depth_0,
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
    fn registry_modules_are_logger_or_error_logger() {
        for e in BIF_REGISTRY {
            assert!(
                matches!(e.module, "logger" | "error_logger" | "logger_formatter"),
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
    fn registry_has_the_8_levels_at_arities_1_2_3() {
        let levels = [
            "emergency",
            "alert",
            "critical",
            "error",
            "warning",
            "notice",
            "info",
            "debug",
        ];
        for lvl in levels {
            for arity in 1..=3 {
                assert!(
                    BIF_REGISTRY
                        .iter()
                        .any(|e| e.module == "logger" && e.function == lvl && e.arity == arity),
                    "missing logger:{lvl}/{arity}"
                );
            }
        }
    }
}
