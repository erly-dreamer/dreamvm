//! `error_logger` / SASL report shaping.
//!
//! The legacy `error_logger` API (`error_report/1,2`, `info_report`,
//! `warning_report`, `error_msg`/`format`) is, in modern OTP, a thin shim that
//! calls `logger:log/3` with a fixed level and a report-shaped message. SASL
//! crash / supervisor / progress reports flow through the same path: a
//! `gen_server`/`supervisor` crash produces a `{report, Report}` log event at
//! level `error` (crash/supervisor) or `info`/`notice` (progress).
//!
//! OTP source of truth:
//! - `lib/kernel/src/error_logger.erl:402-456,479-530,620-694` -- the
//!   `error_msg`/`*_report` shims and the level each maps to.
//! - `lib/stdlib/src/error_logger_tty_h.erl:185-196` -- the legacy title
//!   strings (`"ERROR REPORT"`, `"INFO REPORT"`, `"WARNING REPORT"`) and the
//!   `format_term_list/2` proplist rendering.
//!
//! This module owns (a) the mapping from a legacy `error_logger` entry point
//! to its `logger` level, and (b) the human-readable SASL-style title for a
//! report, so the ring buffer and the `tracing` event carry the same framing
//! an operator expects from `=ERROR REPORT=` output.

use crate::level::Level;

/// Which legacy `error_logger` entry point produced a report. Determines the
/// `logger` level and the SASL title.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportKind {
    /// `error_logger:error_report/1,2` and `error_msg`/`format`.
    ///
    /// OTP: `error_logger.erl:402` (`error_msg` -> `logger:log(error, ...)`)
    /// and `:479` (`error_report` -> `logger:log(error, ...)`).
    Error,
    /// `error_logger:warning_report/1,2` and `warning_msg`.
    ///
    /// OTP: `error_logger.erl:578`. The `warning_map/0` remap (warnings to
    /// error/info) is governed by an emulator flag; DREAM keeps the default
    /// `warning` mapping, which is OTP's default.
    Warning,
    /// `error_logger:info_report/1,2` and `info_msg`.
    ///
    /// OTP: `error_logger.erl:644` (`info_report` -> `logger:log(notice, ...)`
    /// for `std_info`). DREAM maps `info_report` to `notice`, matching the
    /// modern shim.
    Info,
}

impl ReportKind {
    /// The `logger` level this report kind maps to.
    ///
    /// OTP source: the `logger:log(<Level>, ...)` call in each
    /// `error_logger.erl` shim. `error_*` -> `error`, `warning_*` ->
    /// `warning`, `info_*` -> `notice` (the modern `std_info` mapping).
    pub fn level(self) -> Level {
        match self {
            ReportKind::Error => Level::Error,
            ReportKind::Warning => Level::Warning,
            ReportKind::Info => Level::Notice,
        }
    }

    /// The legacy SASL title for this report kind.
    ///
    /// OTP source: `error_logger_tty_h.erl:185-196` `parse_event/2`.
    pub fn title(self) -> &'static str {
        match self {
            ReportKind::Error => "ERROR REPORT",
            ReportKind::Warning => "WARNING REPORT",
            ReportKind::Info => "INFO REPORT",
        }
    }
}

/// Build the SASL-style framed message: `"=<TITLE>= <body>"`.
///
/// OTP's `error_logger_tty_h` prints a multi-line `\n=ERROR REPORT==== <ts> ===`
/// header followed by the indented term list. DREAM renders a single-line
/// framing (`=ERROR REPORT= <body>`) so the event fits one ring-buffer entry
/// and one `tracing` event; the timestamp is supplied by the `tracing`
/// subscriber, not embedded in the body. The title and body content match OTP;
/// only the layout is condensed.
pub fn frame(kind: ReportKind, body: &str) -> String {
    format!("={}= {}", kind.title(), body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_kind_levels_match_otp_shims() {
        assert_eq!(ReportKind::Error.level(), Level::Error);
        assert_eq!(ReportKind::Warning.level(), Level::Warning);
        // info_report maps to notice in the modern shim.
        assert_eq!(ReportKind::Info.level(), Level::Notice);
    }

    #[test]
    fn titles_match_error_logger_tty_h() {
        assert_eq!(ReportKind::Error.title(), "ERROR REPORT");
        assert_eq!(ReportKind::Warning.title(), "WARNING REPORT");
        assert_eq!(ReportKind::Info.title(), "INFO REPORT");
    }

    #[test]
    fn frame_wraps_title_and_body() {
        assert_eq!(
            frame(ReportKind::Error, "crash in foo"),
            "=ERROR REPORT= crash in foo"
        );
    }
}
