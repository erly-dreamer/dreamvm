//! Local-time zone rules for `erlang:localtime_to_universaltime/1,2` and
//! `erlang:universaltime_to_localtime/1`.
//!
//! ERTS answers these with the C library's `mktime` and `localtime_r`. The
//! zone comes from `jiff`, which resolves `TZ` and `/etc/localtime` as the C
//! library does and reads the TZif transitions and POSIX TZ footer. This
//! module keeps only glibc's `mktime` decisions on top of it: `mktime`
//! honours the `isdst` hint by the flag rather than by the size of the
//! offset, which matters for negative-DST zones such as Africa/Casablanca.

use std::sync::atomic::{AtomicI64, Ordering};

use jiff::Timestamp;
use jiff::tz::{TimeZone, TimeZoneTransition};

/// The UTC offset the previous `mktime` result had, which glibc keeps in a
/// process-wide static and uses as its next starting guess. `i64::MIN` means
/// no call has happened yet.
static LAST_MKTIME_OFFSET: AtomicI64 = AtomicI64::new(i64::MIN);

/// How far `mktime` looks for a period with the requested `isdst`
/// (glibc's `mktime.c` probes up to about 536 days either side).
const ISDST_SEARCH_SECONDS: i64 = 536_454_000;

/// A local-time type: the offset east of UTC in seconds and its DST flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LocalType {
    utoff: i64,
    isdst: bool,
}

/// The zone the C library would use for this process.
pub(crate) struct Zone(TimeZone);

/// The zone for the current `TZ` and `/etc/localtime`.
pub(crate) fn current_zone() -> Zone {
    Zone(TimeZone::system())
}

fn timestamp(seconds: i64) -> Timestamp {
    Timestamp::from_second(seconds).unwrap_or(if seconds < 0 {
        Timestamp::MIN
    } else {
        Timestamp::MAX
    })
}

/// Seconds in 400 Gregorian years, after which weekdays, leap years, and a
/// zone's recurring rule all repeat.
const GREGORIAN_CYCLE_SECONDS: i64 = 146_097 * 86_400;

/// Whole 400-year cycles that move an instant past `jiff`'s year range
/// (which ends at 9999) back to the same point of the cycle starting at 2400.
/// That is after every zone's listed transitions, where only the recurring
/// footer rule applies, so it gives the answer the C library computes for
/// the far-future year.
fn cycle_shift(seconds: i64) -> i64 {
    const YEAR_9000: i64 = 221_845_392_000;
    const YEAR_2400: i64 = 13_569_465_600;
    if seconds < YEAR_9000 {
        return 0;
    }
    (seconds - YEAR_2400).div_euclid(GREGORIAN_CYCLE_SECONDS) * GREGORIAN_CYCLE_SECONDS
}

fn local_type(transition: &TimeZoneTransition<'_>) -> LocalType {
    LocalType {
        utoff: i64::from(transition.offset().seconds()),
        isdst: transition.dst().is_dst(),
    }
}

impl Zone {
    /// The local-time type in effect at the UTC instant `utc`.
    fn type_at(&self, utc: i64) -> LocalType {
        let info = self.0.to_offset_info(timestamp(utc));
        LocalType {
            utoff: i64::from(info.offset().seconds()),
            isdst: info.dst().is_dst(),
        }
    }

    /// Every UTC instant whose local time is `local` (seconds since the epoch
    /// read as if UTC), earliest first: none in a skipped hour, two in a
    /// repeated one.
    fn candidates(&self, local: i64) -> Vec<(i64, LocalType)> {
        let mut out: Vec<(i64, LocalType)> = Vec::new();
        for probe in [local - 2 * 86_400, local, local + 2 * 86_400] {
            let ty = self.type_at(probe);
            let utc = local - ty.utoff;
            if self.type_at(utc) == ty && !out.iter().any(|&(u, _)| u == utc) {
                out.push((utc, ty));
            }
        }
        out.sort_by_key(|&(utc, _)| utc);
        out
    }

    /// The type with `isdst` nearest in time to the local instant `local`,
    /// as `mktime` finds when the hint disagrees with the actual flag.
    fn nearest_with_isdst(&self, local: i64, isdst: bool) -> Option<LocalType> {
        let distance = |t: &TimeZoneTransition<'_>| (t.timestamp().as_second() - local).abs();
        let at = timestamp(local);
        let nearby = self
            .0
            .following(at)
            .take_while(|t| distance(t) <= ISDST_SEARCH_SECONDS)
            .chain(
                self.0
                    .preceding(at)
                    .take_while(|t| distance(t) <= ISDST_SEARCH_SECONDS),
            );
        let best = nearby
            .filter(|t| t.dst().is_dst() == isdst)
            .min_by_key(distance);
        if let Some(t) = best {
            return Some(local_type(&t));
        }
        // The type before the first transition has no transition of its own.
        let first = self.0.following(Timestamp::MIN).next()?;
        let before = self.type_at(first.timestamp().as_second() - 1);
        (before.isdst == isdst && distance(&first) <= ISDST_SEARCH_SECONDS).then_some(before)
    }

    /// `mktime(tm)` for the local instant `local` with `tm_isdst` taken from
    /// `hint`: the UTC instant it denotes.
    pub(crate) fn local_to_utc(&self, local: i64, hint: Option<bool>) -> i64 {
        let shift = cycle_shift(local);
        let utc = self.resolve_local(local - shift, hint) + shift;
        LAST_MKTIME_OFFSET.store(local - utc, Ordering::Relaxed);
        utc
    }

    fn resolve_local(&self, local: i64, hint: Option<bool>) -> i64 {
        let candidates = self.candidates(local);
        if let Some(isdst) = hint {
            if let Some(&(utc, _)) = candidates.iter().find(|(_, ty)| ty.isdst == isdst) {
                return utc;
            }
            if let Some(ty) = self.nearest_with_isdst(local, isdst) {
                return local - ty.utoff;
            }
            // glibc finds no period with the requested flag nearby and
            // "assumes one-hour DST", unless the zone changes no more.
            if let Some(&(utc, ty)) = candidates.first()
                && self.0.following(timestamp(utc)).next().is_some()
            {
                return utc - 3600 * (i64::from(isdst) - i64::from(ty.isdst));
            }
        }
        // A repeated local time resolves like glibc's `mktime`, which starts
        // from the offset its previous call found: the reading with that
        // offset, else (on a first call) the earliest one.
        let guess = LAST_MKTIME_OFFSET.load(Ordering::Relaxed);
        candidates
            .iter()
            .find(|(_, ty)| ty.utoff == guess)
            .or(candidates.first())
            .map_or_else(|| self.skipped_local_to_utc(local), |&(utc, _)| utc)
    }

    /// A local time inside a forward jump. `mktime` oscillates between the
    /// instants the offsets before and after the jump give and, with no hint,
    /// prefers the one whose own type is daylight time.
    fn skipped_local_to_utc(&self, local: i64) -> i64 {
        let before = local - self.type_at(local - 86_400).utoff;
        let after = local - self.type_at(local + 86_400).utoff;
        match (self.type_at(before).isdst, self.type_at(after).isdst) {
            (false, true) => after,
            _ => before,
        }
    }

    /// `localtime_r`: the local instant (seconds since the epoch read as if
    /// UTC) for the UTC instant `utc`.
    pub(crate) fn utc_to_local(&self, utc: i64) -> i64 {
        let shift = cycle_shift(utc);
        utc + self.type_at(utc - shift).utoff
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_rule_zone_resolves_skipped_time_and_hints() {
        let zone = Zone(TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap());
        let switch = crate::time_calendar::calendar_to_posix(2024, 3, 10, 7, 0, 0);
        assert!(!zone.type_at(switch - 1).isdst);
        assert!(zone.type_at(switch).isdst);
        let local = crate::time_calendar::calendar_to_posix(2024, 3, 10, 2, 30, 0);
        assert_eq!(zone.local_to_utc(local, Some(true)) - local, 4 * 3600);
        assert_eq!(zone.local_to_utc(local, Some(false)) - local, 5 * 3600);
    }
}
