//! OTP log levels, their severity ordering, and the 8 -> 5 map onto `tracing`.
//!
//! OTP defines eight syslog severities plus the two sentinels `none` and
//! `all`. The integer ordering is load-bearing: the `allow/2` hot-gate
//! compares a log event's severity int against the configured threshold int,
//! and a numerically-higher (less severe) event is dropped before any
//! formatting happens.
//!
//! OTP source of truth:
//! - `lib/kernel/src/logger_internal.hrl:72-81` -- the severity int defines
//!   (`LOG_NONE = -1`, `EMERGENCY = 0` .. `DEBUG = 7`, `LOG_ALL = 10`).
//! - `lib/kernel/src/logger_config.erl:171-181` -- `level_to_int/1`.
//! - `lib/kernel/src/logger_config.erl` `less_or_equal_level/2` -- the gate:
//!   `level_int(Level) =< ThresholdInt`.

/// One of OTP's eight syslog severity levels.
///
/// Ordered most-severe to least-severe; the discriminant matches OTP's
/// `level_to_int/1` so [`Level::severity_int`] is a direct cast. `none` and
/// `all` are configuration sentinels, not event levels, and are modelled
/// separately by [`Threshold`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    /// System is unusable. OTP `emergency` (severity int 0).
    Emergency,
    /// Action must be taken immediately. OTP `alert` (1).
    Alert,
    /// Critical conditions. OTP `critical` (2).
    Critical,
    /// Error conditions. OTP `error` (3).
    Error,
    /// Warning conditions. OTP `warning` (4).
    Warning,
    /// Normal but significant conditions. OTP `notice` (5).
    Notice,
    /// Informational messages. OTP `info` (6).
    Info,
    /// Debug-level messages. OTP `debug` (7).
    Debug,
}

impl Level {
    /// The OTP severity integer for this level.
    ///
    /// OTP source: `logger_config.erl:172-180` `level_to_int/1`. Lower is
    /// more severe; this is the value the `allow/2` gate compares.
    #[inline]
    pub fn severity_int(self) -> i8 {
        match self {
            Level::Emergency => 0,
            Level::Alert => 1,
            Level::Critical => 2,
            Level::Error => 3,
            Level::Warning => 4,
            Level::Notice => 5,
            Level::Info => 6,
            Level::Debug => 7,
        }
    }

    /// Parse a level from its OTP atom name (`"emergency"` .. `"debug"`).
    ///
    /// Returns `None` for anything that is not one of the eight event levels
    /// (including the `none` / `all` sentinels and the deprecated `warning_msg`
    /// shorthand, which callers normalise before reaching here).
    #[inline]
    pub fn from_atom_name(name: &str) -> Option<Level> {
        Some(match name {
            "emergency" => Level::Emergency,
            "alert" => Level::Alert,
            "critical" => Level::Critical,
            "error" => Level::Error,
            "warning" => Level::Warning,
            "notice" => Level::Notice,
            "info" => Level::Info,
            "debug" => Level::Debug,
            _ => return None,
        })
    }

    /// The canonical OTP atom name for this level.
    #[inline]
    pub fn atom_name(self) -> &'static str {
        match self {
            Level::Emergency => "emergency",
            Level::Alert => "alert",
            Level::Critical => "critical",
            Level::Error => "error",
            Level::Warning => "warning",
            Level::Notice => "notice",
            Level::Info => "info",
            Level::Debug => "debug",
        }
    }

    /// Map this OTP level onto a `tracing` level (the 8 -> 5 collapse).
    ///
    /// Per `docs/crates/dreamvm-logging.md`:
    /// - `emergency`/`alert`/`critical`/`error` -> `tracing::ERROR`
    /// - `warning` -> `tracing::WARN`
    /// - `notice`/`info` -> `tracing::INFO`
    /// - `debug` -> `tracing::DEBUG`
    ///
    /// `tracing::TRACE` is intentionally unused by the OTP mapping; it is
    /// reserved for DREAM-internal trace spans. The original OTP severity is
    /// preserved as the `otp.level` field on the emitted event, so the
    /// collapse loses no information.
    #[inline]
    pub fn to_tracing(self) -> tracing::Level {
        match self {
            Level::Emergency | Level::Alert | Level::Critical | Level::Error => {
                tracing::Level::ERROR
            }
            Level::Warning => tracing::Level::WARN,
            Level::Notice | Level::Info => tracing::Level::INFO,
            Level::Debug => tracing::Level::DEBUG,
        }
    }
}

/// A configured level threshold: either a concrete [`Level`] or one of OTP's
/// two sentinels (`none` discards everything, `all` keeps everything).
///
/// The primary level and per-module levels are thresholds, not event levels:
/// OTP lets you set a module's level to `none` or `all`. Default primary level
/// is `notice` per `logger_server.erl:420` (`#{level=>notice,...}`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Threshold {
    /// `none`: drop every event. OTP `LOG_NONE = -1`.
    None,
    /// A concrete level: keep events at least as severe as this.
    Level(Level),
    /// `all`: keep every event. OTP `LOG_ALL = 10`.
    All,
}

impl Threshold {
    /// The OTP threshold integer.
    ///
    /// OTP source: `logger_internal.hrl:72-81`. `none` is `-1`, `all` is `10`;
    /// concrete levels are their `severity_int`.
    #[inline]
    fn int(self) -> i8 {
        match self {
            Threshold::None => -1,
            Threshold::Level(l) => l.severity_int(),
            Threshold::All => 10,
        }
    }

    /// The `allow/2` hot-gate: does an event at `level` pass this threshold?
    ///
    /// OTP `less_or_equal_level/2` (`logger_config.erl`): an event is allowed
    /// iff `level_int(Level) =< ThresholdInt`. Lower severity int = more
    /// severe, so a more-severe event always passes a less-severe threshold,
    /// and the threshold acts as "log this level and everything more severe".
    #[inline]
    pub fn allows(self, level: Level) -> bool {
        level.severity_int() <= self.int()
    }

    /// Parse a threshold from an atom name. Accepts the eight event levels
    /// plus the `none` / `all` sentinels.
    #[inline]
    pub fn from_atom_name(name: &str) -> Option<Threshold> {
        match name {
            "none" => Some(Threshold::None),
            "all" => Some(Threshold::All),
            other => Level::from_atom_name(other).map(Threshold::Level),
        }
    }
}

impl Default for Threshold {
    /// OTP's default primary level is `notice`.
    ///
    /// OTP source: `logger_server.erl:420` (`#{level=>notice,...}`).
    fn default() -> Self {
        Threshold::Level(Level::Notice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_ints_match_otp_defines() {
        // logger_internal.hrl:73-80
        assert_eq!(Level::Emergency.severity_int(), 0);
        assert_eq!(Level::Alert.severity_int(), 1);
        assert_eq!(Level::Critical.severity_int(), 2);
        assert_eq!(Level::Error.severity_int(), 3);
        assert_eq!(Level::Warning.severity_int(), 4);
        assert_eq!(Level::Notice.severity_int(), 5);
        assert_eq!(Level::Info.severity_int(), 6);
        assert_eq!(Level::Debug.severity_int(), 7);
    }

    #[test]
    fn the_8_to_5_tracing_map_is_per_scope_doc() {
        assert_eq!(Level::Emergency.to_tracing(), tracing::Level::ERROR);
        assert_eq!(Level::Alert.to_tracing(), tracing::Level::ERROR);
        assert_eq!(Level::Critical.to_tracing(), tracing::Level::ERROR);
        assert_eq!(Level::Error.to_tracing(), tracing::Level::ERROR);
        assert_eq!(Level::Warning.to_tracing(), tracing::Level::WARN);
        assert_eq!(Level::Notice.to_tracing(), tracing::Level::INFO);
        assert_eq!(Level::Info.to_tracing(), tracing::Level::INFO);
        assert_eq!(Level::Debug.to_tracing(), tracing::Level::DEBUG);
    }

    #[test]
    fn allow_gate_matches_otp_less_or_equal_semantics() {
        // Threshold = notice (5): notice + everything more severe passes;
        // info (6) and debug (7) are dropped.
        let t = Threshold::Level(Level::Notice);
        assert!(t.allows(Level::Emergency));
        assert!(t.allows(Level::Error));
        assert!(t.allows(Level::Notice));
        assert!(!t.allows(Level::Info));
        assert!(!t.allows(Level::Debug));
    }

    #[test]
    fn none_and_all_sentinels() {
        assert!(!Threshold::None.allows(Level::Emergency));
        assert!(Threshold::All.allows(Level::Debug));
        assert!(Threshold::All.allows(Level::Emergency));
    }

    #[test]
    fn default_primary_level_is_notice() {
        // logger_server.erl:420
        assert_eq!(Threshold::default(), Threshold::Level(Level::Notice));
    }

    #[test]
    fn threshold_parse_roundtrip() {
        assert_eq!(
            Threshold::from_atom_name("error"),
            Some(Threshold::Level(Level::Error))
        );
        assert_eq!(Threshold::from_atom_name("none"), Some(Threshold::None));
        assert_eq!(Threshold::from_atom_name("all"), Some(Threshold::All));
        assert_eq!(Threshold::from_atom_name("bogus"), None);
    }
}
