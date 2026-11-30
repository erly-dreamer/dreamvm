//! Native readers for the Linux `/proc` pseudo-files OTP's `os_mon` parses.
//!
//! These are kernel-synthesised, bounded, fast `read(2)`s. Reading them
//! with `std::fs` matches the posture OTP itself takes: `cpu_sup` reads
//! `/proc/loadavg` inline with `file:open(..., [read,raw])`. There is no
//! async runtime dependency and no `block_on`.
//!
//! The pure parsers (`parse_loadavg`, `parse_meminfo`, `parse_proc_stat`)
//! take an already-read string so snapshot-deterministic tests can feed a
//! captured `/proc` snapshot and assert the exact derived values without
//! touching the host.

use std::io;

// ===========================================================================
// /proc/loadavg
// ===========================================================================

/// The fields `cpu_sup` reads from `/proc/loadavg` via
/// `io_lib:fread("~f ~f ~f ~d/~d", ...)`:
/// `{Load1, Load5, Load15, PRun, PTotal}`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoadAvg {
    /// 1-minute load average.
    pub load1: f64,
    /// 5-minute load average.
    pub load5: f64,
    /// 15-minute load average.
    pub load15: f64,
    /// Currently-runnable scheduling entities (the `/` numerator).
    pub runnable: u64,
    /// Total scheduling entities, the `/`-denominator field `nprocs/0`
    /// returns.
    pub total: u64,
}

/// Parse `/proc/loadavg`. Returns `None` if the first line does not have the
/// `Load1 Load5 Load15 Runnable/Total ...` shape OTP's `fread` pattern
/// requires, or if a load average is not a finite, non-negative number.
///
/// Format (`man 5 proc`): `0.52 0.41 0.37 1/512 12345`. OTP reads only the
/// first five fields; the trailing last-pid field is ignored.
pub fn parse_loadavg(contents: &str) -> Option<LoadAvg> {
    let load = |field: &str| {
        field
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.0)
    };
    let line = contents.lines().next()?;
    let mut fields = line.split_whitespace();
    let load1 = load(fields.next()?)?;
    let load5 = load(fields.next()?)?;
    let load15 = load(fields.next()?)?;
    let entities = fields.next()?; // "Runnable/Total"
    let (runnable, total) = entities.split_once('/')?;
    let runnable = runnable.parse::<u64>().ok()?;
    let total = total.parse::<u64>().ok()?;
    Some(LoadAvg {
        load1,
        load5,
        load15,
        runnable,
        total,
    })
}

/// Read and parse `/proc/loadavg` from the host.
///
/// # Errors
///
/// Returns the underlying [`io::Error`] if `/proc/loadavg` cannot be read,
/// or an `InvalidData` error if its first line does not match the
/// [`parse_loadavg`] shape.
pub fn read_loadavg() -> io::Result<LoadAvg> {
    let contents = std::fs::read_to_string("/proc/loadavg")?;
    parse_loadavg(&contents)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed /proc/loadavg"))
}

/// OTP's `cpu_sup:sunify/1`: `round(Val * 256)`. A load of `1.00` yields `256`.
/// Erlang `round/1` is round-half-away-from-zero; load averages are
/// non-negative, so Rust's `f64::round` (also half-away-from-zero) matches.
pub fn sunify(val: f64) -> i64 {
    (val * 256.0).round() as i64
}

// ===========================================================================
// /proc/meminfo
// ===========================================================================

/// The kB fields `memsup` reads from `/proc/meminfo`. Each
/// is `Option` because not every kernel exposes every field (e.g. older
/// kernels lack `MemAvailable`; a swap-less host may still list `SwapTotal: 0`,
/// but we do not assume presence). Values are in **kB** as `/proc/meminfo`
/// reports them; the byte conversion (`* 1024`) happens at the BIF boundary,
/// matching the `pagesize = 1024` `memsup` uses for procfs.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct MemInfo {
    /// `MemTotal` kB.
    pub total: Option<u64>,
    /// `MemFree` kB.
    pub free: Option<u64>,
    /// `MemAvailable` kB.
    pub available: Option<u64>,
    /// `Buffers` kB.
    pub buffers: Option<u64>,
    /// `Cached` kB.
    pub cached: Option<u64>,
    /// `SReclaimable` kB, folded into `cached_memory` (OTP maps both
    /// `MEM_CACHED` and `MEM_CACHED_X` to the same atom and sums them).
    pub sreclaimable: Option<u64>,
    /// `SwapTotal` kB.
    pub swap_total: Option<u64>,
    /// `SwapFree` kB.
    pub swap_free: Option<u64>,
}

/// Parse `/proc/meminfo`. Each line is `Key:<ws>Value kB`
/// (`man 5 proc`). We key on the exact field name so that `Cached:` is not
/// confused with `SwapCached:` (the C side uses `strstr("Cached:")`, which
/// works only because `Cached:` precedes `SwapCached:` in the file; matching
/// the full key is the robust reading of the same intent).
pub fn parse_meminfo(contents: &str) -> MemInfo {
    let mut mem = MemInfo::default();
    for line in contents.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        // The value is the first whitespace-separated token of the remainder
        // (the trailing " kB" unit is dropped).
        let Some(value) = rest
            .split_whitespace()
            .next()
            .and_then(|v| v.parse::<u64>().ok())
        else {
            continue;
        };
        match key {
            "MemTotal" => mem.total = Some(value),
            "MemFree" => mem.free = Some(value),
            "MemAvailable" => mem.available = Some(value),
            "Buffers" => mem.buffers = Some(value),
            "Cached" => mem.cached = Some(value),
            "SReclaimable" => mem.sreclaimable = Some(value),
            "SwapTotal" => mem.swap_total = Some(value),
            "SwapFree" => mem.swap_free = Some(value),
            _ => {}
        }
    }
    mem
}

/// Read and parse `/proc/meminfo` from the host.
///
/// # Errors
///
/// Returns the underlying [`io::Error`] if `/proc/meminfo` cannot be read.
/// Malformed lines are skipped by [`parse_meminfo`], so a partially readable
/// file yields the fields that did parse rather than an error.
pub fn read_meminfo() -> io::Result<MemInfo> {
    let contents = std::fs::read_to_string("/proc/meminfo")?;
    Ok(parse_meminfo(&contents))
}

// ===========================================================================
// /proc/stat -- per-CPU jiffy counters (cpu_sup:util)
// ===========================================================================

/// One per-CPU counter row from `/proc/stat`.
///
/// OTP's `cpu_sup` `sscanf`s
/// `"cpu%u %llu %llu %llu %llu %llu %llu %llu %llu"` positionally into
/// `{id, user, nice_user, kernel, idle, io_wait, hard_irq, soft_irq, steal}`
/// (the `/proc/stat` columns `user nice system idle iowait irq softirq steal`
/// in order; OTP names column 3 `kernel`, column 5 `io_wait`, etc.). Trailing
/// `guest`/`guest_nice` columns are ignored, exactly as the C `sscanf` ignores
/// them. All fields are jiffy (USER_HZ tick) counters since boot.
pub use dreamvm_resources::os_monitor::CpuCounters as CpuStat;

/// Parse the per-CPU (`cpuN ...`) lines of `/proc/stat`.
///
/// OTP's `cpu_sup` `util_measure` discards the aggregate `cpu ` line and reads
/// only the per-CPU rows; we mirror that by keeping lines whose tag is
/// `cpu<digit>` and skipping the bare `cpu ` aggregate. Returns the rows in
/// file order (ascending CPU index, as the kernel emits them). Every row must
/// carry the `user nice system idle` counters; the later `iowait irq softirq
/// steal` columns are optional (older kernels end before them) and read as
/// zero when absent. A row missing a required counter, or with a counter that
/// is not an unsigned integer, is skipped.
pub fn parse_proc_stat(contents: &str) -> Vec<CpuStat> {
    let mut cpus = Vec::new();
    for line in contents.lines() {
        // Per-CPU rows are tagged `cpu0`, `cpu1`, ...; the aggregate is `cpu `
        // (whitespace immediately after the tag). The tag and the index are not
        // whitespace-separated, so require a digit *immediately* after `cpu` to
        // distinguish a per-CPU row from the aggregate -- exactly as
        // util_measure discards the first (aggregate) line and reads only
        // `cpuN` rows.
        let Some(rest) = line.strip_prefix("cpu") else {
            continue;
        };
        if !rest.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        // `rest` is `<id> <counters...>` (the id was glued to the `cpu` tag).
        let mut fields = rest.split_whitespace();
        let Some(id_field) = fields.next() else {
            continue;
        };
        let Ok(id) = id_field.parse::<u64>() else {
            continue;
        };
        // Eight positional counters: the first four (through `idle`) are
        // required, the rest read as 0 when a kernel omits them.
        let mut counters = [0u64; 8];
        let mut present = 0;
        let mut valid = true;
        for (slot, field) in counters.iter_mut().zip(fields) {
            match field.parse::<u64>() {
                Ok(value) => *slot = value,
                Err(_) => valid = false,
            }
            present += 1;
        }
        if !valid || present < 4 {
            continue;
        }
        let [
            user,
            nice_user,
            kernel,
            idle,
            io_wait,
            hard_irq,
            soft_irq,
            steal,
        ] = counters;
        cpus.push(CpuStat {
            id,
            user,
            nice_user,
            kernel,
            idle,
            io_wait,
            hard_irq,
            soft_irq,
            steal,
        });
    }
    cpus
}

/// Read and parse the per-CPU rows of `/proc/stat` from the host.
///
/// # Errors
///
/// Returns the underlying [`io::Error`] if `/proc/stat` cannot be read, or an
/// `InvalidData` error if it contains no per-CPU rows or their CPU ids are not
/// unique and ascending.
pub fn read_proc_stat() -> io::Result<Vec<CpuStat>> {
    let contents = std::fs::read_to_string("/proc/stat")?;
    let cpus = parse_proc_stat(&contents);
    if cpus.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "no per-CPU lines in /proc/stat",
        ));
    }
    if !cpus.windows(2).all(|pair| pair[0].id < pair[1].id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "/proc/stat CPU ids are not unique and ascending",
        ));
    }
    Ok(cpus)
}

#[cfg(test)]
mod tests {
    use super::*;

    // A captured /proc/loadavg snapshot. The deterministic differential: the
    // derived values below are recomputed from THIS exact input, so the
    // assertion is on real arithmetic, not a fabricated shape.
    const LOADAVG_SNAPSHOT: &str = "0.52 0.41 0.37 1/512 98765\n";

    #[test]
    fn loadavg_parses_the_five_fields() {
        let la = parse_loadavg(LOADAVG_SNAPSHOT).expect("snapshot parses");
        assert_eq!(la.load1, 0.52);
        assert_eq!(la.load5, 0.41);
        assert_eq!(la.load15, 0.37);
        assert_eq!(la.runnable, 1);
        assert_eq!(la.total, 512); // <- nprocs/0 returns PTotal
    }

    #[test]
    fn sunify_matches_otp_round_times_256() {
        // round(0.52 * 256) = round(133.12) = 133
        assert_eq!(sunify(0.52), 133);
        // round(1.00 * 256) = 256 (the OTP doc's worked example)
        assert_eq!(sunify(1.00), 256);
        // round(0.0) = 0
        assert_eq!(sunify(0.0), 0);
    }

    #[test]
    fn loadavg_rejects_garbage() {
        assert!(parse_loadavg("").is_none());
        assert!(parse_loadavg("not a loadavg line").is_none());
        assert!(parse_loadavg("0.1 0.2 0.3 noslash 5").is_none());
    }

    // A captured /proc/meminfo snapshot (trimmed to the fields os_mon reads,
    // interleaved with fields it ignores -- including SwapCached, which must
    // NOT be picked up as Cached).
    const MEMINFO_SNAPSHOT: &str = "\
MemTotal:       16384000 kB
MemFree:         2048000 kB
MemAvailable:    9000000 kB
Buffers:          512000 kB
Cached:          4096000 kB
SwapCached:        12345 kB
Active:          7000000 kB
SReclaimable:     256000 kB
SwapTotal:       8192000 kB
SwapFree:        8000000 kB
";

    #[test]
    fn meminfo_parses_the_fields_os_mon_reads() {
        let mi = parse_meminfo(MEMINFO_SNAPSHOT);
        assert_eq!(mi.total, Some(16_384_000));
        assert_eq!(mi.free, Some(2_048_000));
        assert_eq!(mi.available, Some(9_000_000));
        assert_eq!(mi.buffers, Some(512_000));
        assert_eq!(mi.cached, Some(4_096_000));
        assert_eq!(mi.sreclaimable, Some(256_000));
        assert_eq!(mi.swap_total, Some(8_192_000));
        assert_eq!(mi.swap_free, Some(8_000_000));
    }

    #[test]
    fn meminfo_does_not_confuse_cached_with_swapcached() {
        let mi = parse_meminfo(MEMINFO_SNAPSHOT);
        // SwapCached (12345) must not leak into `cached` (4096000).
        assert_eq!(mi.cached, Some(4_096_000));
    }

    #[test]
    fn meminfo_tolerates_missing_fields() {
        let mi = parse_meminfo("MemTotal: 1000 kB\nMemFree: 500 kB\n");
        assert_eq!(mi.total, Some(1000));
        assert_eq!(mi.free, Some(500));
        assert_eq!(mi.available, None);
        assert_eq!(mi.swap_total, None);
    }

    // A captured /proc/stat snapshot (two CPUs). The leading aggregate `cpu `
    // line MUST be discarded (cpu_sup.c util_measure's `/*ignore read*/`); the
    // per-CPU rows are read positionally. Columns are
    // `user nice system idle iowait irq softirq steal guest guest_nice`.
    const PROCSTAT_SNAPSHOT: &str = "\
cpu  100 20 50 9000 30 5 15 2 0 0
cpu0 60 10 25 4500 15 3 8 1 0 0
cpu1 40 10 25 4500 15 2 7 1 0 0
intr 123456
ctxt 7890
btime 1700000000
";

    #[test]
    fn proc_stat_skips_the_aggregate_and_reads_per_cpu_rows() {
        let cpus = parse_proc_stat(PROCSTAT_SNAPSHOT);
        assert_eq!(cpus.len(), 2, "two per-CPU rows, aggregate discarded");
        assert_eq!(cpus[0].id, 0);
        assert_eq!(cpus[1].id, 1);
    }

    #[test]
    fn proc_stat_maps_columns_positionally_per_otp() {
        let cpus = parse_proc_stat(PROCSTAT_SNAPSHOT);
        let c0 = cpus[0];
        // user nice system idle iowait irq softirq steal
        assert_eq!(c0.user, 60);
        assert_eq!(c0.nice_user, 10);
        assert_eq!(c0.kernel, 25);
        assert_eq!(c0.idle, 4500);
        assert_eq!(c0.io_wait, 15);
        assert_eq!(c0.hard_irq, 3);
        assert_eq!(c0.soft_irq, 8);
        assert_eq!(c0.steal, 1);
        // busy = user+nice+system+irq+softirq = 60+10+25+3+8 = 106
        assert_eq!(crate::os_mon::util::busy_jiffies(&c0), 106);
        // non_busy = idle+iowait+steal = 4500+15+1 = 4516
        assert_eq!(crate::os_mon::util::non_busy_jiffies(&c0), 4516);
    }

    #[test]
    fn proc_stat_tolerates_missing_steal_column() {
        // Older kernels (pre-2.6.11) omit `steal` and later columns.
        let cpus = parse_proc_stat("cpu  1 2 3 4\ncpu0 1 2 3 400 5 6 7\n");
        assert_eq!(cpus.len(), 1);
        assert_eq!(cpus[0].soft_irq, 7);
        assert_eq!(cpus[0].steal, 0, "absent steal defaults to 0");
    }

    #[test]
    fn proc_stat_skips_a_row_truncated_before_idle() {
        let cpus = parse_proc_stat("cpu0 1\ncpu1 1 2 3\ncpu2 1 2 3 4\n");
        assert_eq!(cpus.len(), 1);
        assert_eq!(cpus[0].id, 2);
        assert_eq!(cpus[0].idle, 4);
    }

    #[test]
    fn proc_stat_skips_a_row_with_an_invalid_counter() {
        let cpus = parse_proc_stat("cpu0 1 2 x 4 5 6 7 8\ncpu1 1 2 3 4 5 6 7 8\n");
        assert_eq!(cpus.len(), 1);
        assert_eq!(cpus[0].id, 1);
    }

    #[test]
    fn loadavg_rejects_values_outside_the_load_domain() {
        assert!(parse_loadavg("-0.5 0.1 0.1 1/2 3").is_none());
        assert!(parse_loadavg("inf 0.1 0.1 1/2 3").is_none());
        assert!(parse_loadavg("0.1 NaN 0.1 1/2 3").is_none());
    }
}
