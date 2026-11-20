//! Local-time zone rules for `erlang:localtime_to_universaltime/1,2` and
//! `erlang:universaltime_to_localtime/1`.
//!
//! ERTS answers these with the C library's `mktime` and `localtime_r`, which
//! read the zone the way glibc does: `TZ` unset means `/etc/localtime`, a
//! leading `:` or `/` names a file, any other value is a name under
//! `TZDIR` (default `/usr/share/zoneinfo`) or, failing that, a POSIX TZ
//! string. A zone file is TZif (RFC 8536): transition instants, each with a
//! local-time type carrying its UTC offset and `isdst` flag, plus a POSIX TZ
//! footer that governs instants after the last listed transition.
//!
//! `mktime` honours the `isdst` hint by the flag, not by the size of the
//! offset, which matters for negative-DST zones such as Africa/Casablanca.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

/// The UTC offset the previous `mktime` result had, which glibc keeps in a
/// process-wide static and uses as its next starting guess. `i64::MIN` means
/// no call has happened yet.
static LAST_MKTIME_OFFSET: AtomicI64 = AtomicI64::new(i64::MIN);

/// A local-time type: the offset east of UTC in seconds and its DST flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LocalType {
    pub utoff: i64,
    pub isdst: bool,
}

const UTC: LocalType = LocalType {
    utoff: 0,
    isdst: false,
};

/// Bound on a zone file; real TZif files are a few kilobytes.
const MAX_ZONE_BYTES: u64 = 1 << 20;

/// How far `mktime` looks for a period with the requested `isdst`
/// (glibc's `mktime.c` probes up to about 536 days either side).
const ISDST_SEARCH_SECONDS: i64 = 536_454_000;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Zone {
    /// UTC instants at which `types[index]` takes effect, ascending.
    transitions: Vec<(i64, usize)>,
    types: Vec<LocalType>,
    /// The rule for instants after the last transition, or for every instant
    /// when the zone has no table.
    footer: Option<PosixRule>,
}

impl Zone {
    fn utc() -> Self {
        Self {
            transitions: Vec::new(),
            types: vec![UTC],
            footer: None,
        }
    }

    /// The local-time type in effect at the UTC instant `utc`.
    pub(crate) fn type_at(&self, utc: i64) -> LocalType {
        match self.transitions.partition_point(|&(at, _)| at <= utc) {
            0 if self.transitions.is_empty() => self
                .footer
                .as_ref()
                .map_or(self.types[0], |rule| rule.type_at(utc)),
            0 => self.types[0],
            n if n == self.transitions.len() && self.footer.is_some() => {
                self.footer.as_ref().map_or(UTC, |rule| rule.type_at(utc))
            }
            n => self.types[self.transitions[n - 1].1],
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
        let beyond_table = self.transitions.last().is_none_or(|&(at, _)| local >= at);
        if beyond_table && let Some(rule) = &self.footer {
            return rule.type_with_isdst(isdst);
        }
        let mut best: Option<(i64, LocalType)> = None;
        let mut consider = |at: i64, ty: LocalType| {
            let distance = (at - local).abs();
            if ty.isdst == isdst
                && distance <= ISDST_SEARCH_SECONDS
                && best.is_none_or(|(d, _)| distance < d)
            {
                best = Some((distance, ty));
            }
        };
        for &(at, index) in &self.transitions {
            consider(at, self.types[index]);
        }
        if let Some(&(first, _)) = self.transitions.first() {
            consider(first - 1, self.types[0]);
        }
        best.map(|(_, ty)| ty)
    }

    /// `mktime(tm)` for the local instant `local` with `tm_isdst` taken from
    /// `hint`: the UTC instant it denotes.
    pub(crate) fn local_to_utc(&self, local: i64, hint: Option<bool>) -> i64 {
        let utc = self.resolve_local(local, hint);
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
            // "assumes one-hour DST". Past the table, a footer without DST
            // leaves the instant as it is.
            if let Some(&(utc, ty)) = candidates.first()
                && self.transitions.last().is_some_and(|&(at, _)| utc < at)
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
        utc + self.type_at(utc).utoff
    }
}

/// The zone the C library would use for this process, reread when `TZ` or
/// `TZDIR` changes.
pub(crate) fn current_zone() -> Arc<Zone> {
    type Cached = (Option<String>, Option<String>, Arc<Zone>);
    static CACHE: Mutex<Option<Cached>> = Mutex::new(None);
    let tz = std::env::var("TZ").ok();
    let tzdir = std::env::var("TZDIR").ok();
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((cached_tz, cached_dir, zone)) = cache.as_ref()
        && *cached_tz == tz
        && *cached_dir == tzdir
    {
        return Arc::clone(zone);
    }
    let zone = Arc::new(load_zone(tz.as_deref(), tzdir.as_deref()));
    *cache = Some((tz, tzdir, Arc::clone(&zone)));
    zone
}

fn load_zone(tz: Option<&str>, tzdir: Option<&str>) -> Zone {
    let read = |path: &std::path::Path| -> Option<Zone> {
        use std::io::Read as _;
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(MAX_ZONE_BYTES)
            .read_to_end(&mut bytes)
            .ok()?;
        parse_tzif(&bytes)
    };
    match tz {
        None => read("/etc/localtime".as_ref()).unwrap_or_else(Zone::utc),
        Some("") => Zone::utc(),
        Some(spec) => {
            let name = spec.strip_prefix(':').unwrap_or(spec);
            let path = if name.starts_with('/') {
                std::path::PathBuf::from(name)
            } else {
                std::path::Path::new(tzdir.unwrap_or("/usr/share/zoneinfo")).join(name)
            };
            // A name cannot climb out of the zone directory.
            let from_file = (!name.contains("..")).then(|| read(&path)).flatten();
            from_file
                .or_else(|| {
                    PosixRule::parse(name).map(|rule| Zone {
                        transitions: Vec::new(),
                        types: vec![rule.std],
                        footer: Some(rule),
                    })
                })
                .unwrap_or_else(Zone::utc)
        }
    }
}

/// Parse a TZif file, preferring its 64-bit (version 2+) data block.
fn parse_tzif(bytes: &[u8]) -> Option<Zone> {
    let header = TzifHeader::parse(bytes)?;
    if header.version == 0 {
        return parse_tzif_block(bytes.get(44..)?, &header, 4).map(|(zone, _)| zone);
    }
    let v1_len = header.block_len(4);
    let v2 = bytes.get(44 + v1_len..)?;
    let v2_header = TzifHeader::parse(v2)?;
    let (mut zone, rest) = parse_tzif_block(v2.get(44..)?, &v2_header, 8)?;
    // The footer is a POSIX TZ string between two newlines.
    let footer = rest.strip_prefix(b"\n")?;
    let end = footer.iter().position(|&b| b == b'\n')?;
    let text = std::str::from_utf8(&footer[..end]).ok()?;
    zone.footer = if text.is_empty() {
        None
    } else {
        PosixRule::parse(text)
    };
    Some(zone)
}

struct TzifHeader {
    version: u8,
    isutcnt: usize,
    isstdcnt: usize,
    leapcnt: usize,
    timecnt: usize,
    typecnt: usize,
    charcnt: usize,
}

impl TzifHeader {
    fn parse(bytes: &[u8]) -> Option<Self> {
        let header = bytes.get(..44)?;
        if &header[..4] != b"TZif" {
            return None;
        }
        let count = |at: usize| -> usize {
            u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
                as usize
        };
        let version = match header[4] {
            0 => 0,
            b'2'..=b'9' => header[4] - b'0',
            _ => return None,
        };
        let header = Self {
            version,
            isutcnt: count(20),
            isstdcnt: count(24),
            leapcnt: count(28),
            timecnt: count(32),
            typecnt: count(36),
            charcnt: count(40),
        };
        (header.typecnt > 0).then_some(header)
    }

    fn block_len(&self, time_size: usize) -> usize {
        self.timecnt * time_size
            + self.timecnt
            + self.typecnt * 6
            + self.charcnt
            + self.leapcnt * (time_size + 4)
            + self.isstdcnt
            + self.isutcnt
    }
}

fn parse_tzif_block<'a>(
    data: &'a [u8],
    header: &TzifHeader,
    time_size: usize,
) -> Option<(Zone, &'a [u8])> {
    let block = data.get(..header.block_len(time_size))?;
    let (times, rest) = block.split_at(header.timecnt * time_size);
    let (indices, rest) = rest.split_at(header.timecnt);
    let (ttinfos, _) = rest.split_at(header.typecnt * 6);
    let types: Vec<LocalType> = ttinfos
        .as_chunks::<6>()
        .0
        .iter()
        .map(|t| LocalType {
            utoff: i64::from(i32::from_be_bytes([t[0], t[1], t[2], t[3]])),
            isdst: t[4] != 0,
        })
        .collect();
    let mut transitions = Vec::with_capacity(header.timecnt);
    for (time, &index) in times.chunks_exact(time_size).zip(indices) {
        let at = if time_size == 8 {
            i64::from_be_bytes(time.try_into().ok()?)
        } else {
            i64::from(i32::from_be_bytes(time.try_into().ok()?))
        };
        let index = usize::from(index);
        if index >= types.len() {
            return None;
        }
        transitions.push((at, index));
    }
    Some((
        Zone {
            transitions,
            types,
            footer: None,
        },
        data.get(block.len()..)?,
    ))
}

/// A POSIX TZ rule such as `EST5EDT,M3.2.0,M11.1.0` or `<+01>-1`.
#[derive(Debug, PartialEq, Eq)]
struct PosixRule {
    std: LocalType,
    dst: Option<DstRule>,
}

#[derive(Debug, PartialEq, Eq)]
struct DstRule {
    dst: LocalType,
    start: (RuleDate, i64),
    end: (RuleDate, i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuleDate {
    /// `Jn`: day 1..=365, never counting February 29.
    Julian(i64),
    /// `n`: day 0..=365, counting February 29.
    Zero(i64),
    /// `Mm.w.d`: weekday `d` of week `w` (5 = last) of month `m`.
    Month { month: u32, week: u32, weekday: u32 },
}

impl PosixRule {
    fn parse(text: &str) -> Option<Self> {
        let mut p = Cursor { text, at: 0 };
        p.name()?;
        let std_off = -p.offset()?;
        let std = LocalType {
            utoff: std_off,
            isdst: false,
        };
        if p.done() {
            return Some(Self { std, dst: None });
        }
        p.name()?;
        let dst_off = if p.peek_is(|c| c == ',') || p.done() {
            std_off + 3600
        } else {
            -p.offset()?
        };
        let dst = LocalType {
            utoff: dst_off,
            isdst: true,
        };
        // Without explicit rules POSIX leaves the dates implementation
        // defined; glibc uses the US rules.
        let (start, end) = if p.done() {
            (
                (
                    RuleDate::Month {
                        month: 3,
                        week: 2,
                        weekday: 0,
                    },
                    7200,
                ),
                (
                    RuleDate::Month {
                        month: 11,
                        week: 1,
                        weekday: 0,
                    },
                    7200,
                ),
            )
        } else {
            p.expect(',')?;
            let start = p.rule()?;
            p.expect(',')?;
            let end = p.rule()?;
            (start, end)
        };
        p.done().then_some(Self {
            std,
            dst: Some(DstRule { dst, start, end }),
        })
    }

    fn type_with_isdst(&self, isdst: bool) -> Option<LocalType> {
        match (&self.dst, isdst) {
            (_, false) => Some(self.std),
            (Some(rule), true) => Some(rule.dst),
            (None, true) => None,
        }
    }

    fn type_at(&self, utc: i64) -> LocalType {
        let Some(rule) = &self.dst else {
            return self.std;
        };
        let year = crate::time_calendar::year_of_epoch_seconds(utc + self.std.utoff);
        // Start is given in standard local time, end in daylight local time.
        let start = rule.start.0.epoch_day(year) * 86_400 + rule.start.1 - self.std.utoff;
        let end = rule.end.0.epoch_day(year) * 86_400 + rule.end.1 - rule.dst.utoff;
        let in_dst = if start < end {
            start <= utc && utc < end
        } else {
            !(end <= utc && utc < start)
        };
        if in_dst { rule.dst } else { self.std }
    }
}

impl RuleDate {
    /// The day, counted from 1970-01-01, this rule names in `year`.
    fn epoch_day(self, year: i64) -> i64 {
        use crate::time_calendar::days_from_civil;
        let jan1 = days_from_civil(year, 1, 1);
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        match self {
            Self::Julian(day) => jan1 + day - 1 + i64::from(leap && day >= 60),
            Self::Zero(day) => jan1 + day,
            Self::Month {
                month,
                week,
                weekday,
            } => {
                let first = days_from_civil(year, month, 1);
                // 1970-01-01 was a Thursday (weekday 4).
                let first_weekday = (first + 4).rem_euclid(7);
                let mut day = first + (i64::from(weekday) - first_weekday).rem_euclid(7);
                day += 7 * (i64::from(week) - 1);
                let next_month = if month == 12 {
                    days_from_civil(year + 1, 1, 1)
                } else {
                    days_from_civil(year, month + 1, 1)
                };
                while day >= next_month {
                    day -= 7;
                }
                day
            }
        }
    }
}

struct Cursor<'a> {
    text: &'a str,
    at: usize,
}

impl Cursor<'_> {
    fn done(&self) -> bool {
        self.at >= self.text.len()
    }

    fn peek(&self) -> Option<char> {
        self.text[self.at..].chars().next()
    }

    fn peek_is(&self, f: impl Fn(char) -> bool) -> bool {
        self.peek().is_some_and(f)
    }

    fn expect(&mut self, c: char) -> Option<()> {
        (self.peek() == Some(c)).then(|| self.at += c.len_utf8())
    }

    /// A zone abbreviation: letters, or anything quoted in `<...>`.
    fn name(&mut self) -> Option<()> {
        if self.expect('<').is_some() {
            let close = self.text[self.at..].find('>')?;
            self.at += close + 1;
            return Some(());
        }
        let start = self.at;
        while self.peek_is(|c| c.is_ascii_alphabetic()) {
            self.at += 1;
        }
        (self.at - start >= 3).then_some(())
    }

    fn number(&mut self) -> Option<i64> {
        let start = self.at;
        while self.peek_is(|c| c.is_ascii_digit()) {
            self.at += 1;
        }
        self.text[start..self.at].parse().ok()
    }

    /// `[+-]hh[:mm[:ss]]` in seconds; the sign is POSIX's (west positive).
    fn offset(&mut self) -> Option<i64> {
        let sign = match self.peek() {
            Some('-') => {
                self.at += 1;
                -1
            }
            Some('+') => {
                self.at += 1;
                1
            }
            _ => 1,
        };
        let mut seconds = self.number()? * 3600;
        if self.expect(':').is_some() {
            seconds += self.number()? * 60;
            if self.expect(':').is_some() {
                seconds += self.number()?;
            }
        }
        Some(sign * seconds)
    }

    /// `date[/time]`, the time defaulting to 02:00.
    fn rule(&mut self) -> Option<(RuleDate, i64)> {
        let date = match self.peek()? {
            'J' => {
                self.at += 1;
                RuleDate::Julian(self.number()?)
            }
            'M' => {
                self.at += 1;
                let month = u32::try_from(self.number()?).ok()?;
                self.expect('.')?;
                let week = u32::try_from(self.number()?).ok()?;
                self.expect('.')?;
                let weekday = u32::try_from(self.number()?).ok()?;
                if !(1..=12).contains(&month) || !(1..=5).contains(&week) || weekday > 6 {
                    return None;
                }
                RuleDate::Month {
                    month,
                    week,
                    weekday,
                }
            }
            _ => RuleDate::Zero(self.number()?),
        };
        let time = if self.expect('/').is_some() {
            self.offset()?
        } else {
            7200
        };
        Some((date, time))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn posix_rules_parse_northern_southern_and_fractional_offsets() {
        let ny = PosixRule::parse("EST5EDT,M3.2.0,M11.1.0").unwrap();
        assert_eq!(ny.std.utoff, -5 * 3600);
        assert_eq!(ny.dst.as_ref().unwrap().dst.utoff, -4 * 3600);
        let casablanca = PosixRule::parse("<+01>-1").unwrap();
        assert_eq!(casablanca.std.utoff, 3600);
        assert!(casablanca.dst.is_none());
        let lord_howe = PosixRule::parse("<+1030>-10:30<+11>-11,M10.1.0,M4.1.0").unwrap();
        assert_eq!(lord_howe.std.utoff, 10 * 3600 + 1800);
        assert_eq!(lord_howe.dst.as_ref().unwrap().dst.utoff, 11 * 3600);
        assert_eq!(PosixRule::parse("EST5EDT,M3.2.0").map(|_| ()), None);
    }

    #[test]
    fn footer_rule_switches_at_local_transition_times() {
        let zone = load_zone(Some("EST5EDT,M3.2.0,M11.1.0"), None);
        // 2024-03-10 02:00 EST is 07:00 UTC; one second earlier is standard.
        let switch = crate::time_calendar::calendar_to_posix(2024, 3, 10, 7, 0, 0);
        assert!(!zone.type_at(switch - 1).isdst);
        assert!(zone.type_at(switch).isdst);
        // The skipped 02:30 takes the standard offset; the hint selects.
        let local = crate::time_calendar::calendar_to_posix(2024, 3, 10, 2, 30, 0);
        assert_eq!(zone.local_to_utc(local, None) - local, 5 * 3600);
        assert_eq!(zone.local_to_utc(local, Some(true)) - local, 4 * 3600);
    }
}
