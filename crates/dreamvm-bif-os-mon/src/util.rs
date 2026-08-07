//! Per-CPU utilization as a delta over `/proc/stat`, shaping `cpu_sup:util/0,1`.
//!
//! This is the one stateful `os_mon` call: each result is the share of
//! CPU cycles spent busy/non-busy since the caller's previous `util`
//! call. OTP's `cpu_sup` keeps the previous `/proc/stat` snapshot per
//! calling process, keyed by an `erlang:monitor`'d client pid.
//!
//! Runtime calls keep that baseline on the interpreter process, so it
//! follows scheduler migration, survives hibernation, and is reclaimed on
//! process exit. Direct BIF-table callers without an interpreter process
//! use the current VM's
//! [`dreamvm_resources::os_monitor::OsMonitorState`] as a fallback. The
//! first call diffs against zero, yielding the since-boot sample (OTP
//! documents this first value as not directly meaningful for short
//! windows).
//!
//! Busy and non-busy classification follows OTP's `cpu_sup`: busy =
//! user + nice_user + kernel + hard_irq + soft_irq, non-busy =
//! wait (io_wait) + idle + steal.

use crate::proc::{self, CpuStat};

/// A busy/non-busy state share, named like OTP's `util_state()` atoms.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StateShare {
    /// The state atom name (`"user"`, `"kernel"`, `"idle"`, ...).
    pub state: &'static str,
    /// Percentage share of CPU cycles in this state over the delta window.
    pub share: f64,
}

/// The per-CPU delta: busy/non-busy jiffy deltas split by state.
///
/// State lists are in OTP's emit order so that the `detailed` proplist matches
/// `cpu_sup` exactly. The C port emits CU_USER, CU_NICE_USER, CU_KERNEL,
/// CU_IO_WAIT, CU_IDLE, CU_HARD_IRQ, CU_SOFT_IRQ, CU_STEAL per CPU and the
/// Erlang side *prepends* each to its busy/non_busy list
/// (`port_receive_cpu_util_entries`), so the final order is the reverse of
/// emission: busy = [soft_irq, hard_irq, kernel, nice_user, user], non_busy =
/// [steal, idle, wait].
#[derive(Debug, Clone, PartialEq)]
pub struct CpuDelta {
    /// CPU index.
    pub cpu: u64,
    /// Busy state jiffy deltas, OTP order `[soft_irq, hard_irq, kernel,
    /// nice_user, user]`.
    pub busy: Vec<(&'static str, u64)>,
    /// Non-busy state jiffy deltas, OTP order `[steal, idle, wait]`.
    pub non_busy: Vec<(&'static str, u64)>,
}

/// Per-CPU jiffy delta between a new and an old `/proc/stat` snapshot.
///
/// Mirrors `cpu_sup`'s `cpu_util_diff/2` for the common same-CPU-set case.
/// `old` is matched by CPU id; a CPU absent from `old` (first call, or a newly
/// onlined CPU) diffs against zero, the clause OTP's `cpu_util_diff` uses when
/// a new CPU appears. Linux counters only ever advance, so the backwards and
/// 32-bit-wrap handling in OTP's `val_diff` is a no-op here on 64-bit jiffy
/// counters; a defensive `saturating_sub` keeps a non-monotonic read (which
/// "should never happen" per OTP's own comment) from underflowing.
pub fn diff(new: &[CpuStat], old: &[CpuStat]) -> Vec<CpuDelta> {
    new.iter()
        .map(|n| {
            let o = old
                .iter()
                .find(|o| o.id == n.id)
                .copied()
                .unwrap_or_default();
            // Emit order reversed to OTP's prepend order (see CpuDelta docs).
            CpuDelta {
                cpu: n.id,
                busy: vec![
                    ("soft_irq", n.soft_irq.saturating_sub(o.soft_irq)),
                    ("hard_irq", n.hard_irq.saturating_sub(o.hard_irq)),
                    ("kernel", n.kernel.saturating_sub(o.kernel)),
                    ("nice_user", n.nice_user.saturating_sub(o.nice_user)),
                    ("user", n.user.saturating_sub(o.user)),
                ],
                non_busy: vec![
                    ("steal", n.steal.saturating_sub(o.steal)),
                    ("idle", n.idle.saturating_sub(o.idle)),
                    ("wait", n.io_wait.saturating_sub(o.io_wait)),
                ],
            }
        })
        .collect()
}

fn state_sum<T>(states: &[(&'static str, T)]) -> u128
where
    T: Copy + Into<u128>,
{
    states.iter().map(|(_, v)| (*v).into()).sum()
}

#[cfg(test)]
pub(crate) fn busy_jiffies(cpu: &CpuStat) -> u64 {
    cpu.user + cpu.nice_user + cpu.kernel + cpu.hard_irq + cpu.soft_irq
}

#[cfg(test)]
pub(crate) fn non_busy_jiffies(cpu: &CpuStat) -> u64 {
    cpu.idle + cpu.io_wait + cpu.steal
}

/// A computed `util_desc()` = `{Cpus, Busy, NonBusy, []}`. `Cpus` is either the
/// atom `all` or a specific CPU index; `Busy`/`NonBusy` are either a single
/// summed percentage or a per-state share list, depending on `detailed`.
#[derive(Debug, Clone, PartialEq)]
pub enum UtilValue {
    /// Summed percentage (bare / non-detailed).
    Summed(f64),
    /// Per-state shares (the `detailed` option).
    Detailed(Vec<StateShare>),
}

/// One `util_desc()`.
#[derive(Debug, Clone, PartialEq)]
pub struct UtilDesc {
    /// `all` (the whole machine) or a specific CPU index.
    pub cpu: UtilCpus,
    /// Busy share(s).
    pub busy: UtilValue,
    /// Non-busy share(s).
    pub non_busy: UtilValue,
}

/// The `Cpus` element of a `util_desc()` (`util_cpus() :: 'all' | integer() |
/// [integer()]`, `cpu_sup.erl`).
#[derive(Debug, Clone, PartialEq)]
pub enum UtilCpus {
    /// The bare aggregate over all CPUs: the atom `all`. Only the
    /// non-detailed aggregate (`util([])` / `util/0`) uses this; OTP's
    /// `cpu_util_rel(_, false, false)` returns `{all, BRel, 100-BRel, []}`.
    All,
    /// The detailed aggregate over all CPUs: the **list of CPU indices**
    /// folded together. OTP's `cpu_util_rel(_, true, false)` accumulates
    /// `cpu = [Cpu|CpuAcc]` in `cpu_util_rel_det`, so the `Cpus` field is the
    /// ascending list of every CPU's index (e.g. `[0,1,...,31]`), NOT `all`.
    Many(Vec<u64>),
    /// A single CPU index (`per_cpu`).
    One(u64),
}

/// Avoid a divide-by-zero when the delta window has zero jiffies (e.g. two
/// `util` calls back-to-back within one tick). OTP charges this to `user` (see
/// `cpu_util_diff`'s `{user, 0} -> {user, 1}` clause); we mirror the spirit by
/// treating a zero total as 0% busy / 100% non-busy, which is what the dash-
/// board renders for an idle window and avoids a NaN.
fn safe_pct(part: u128, total: u128) -> f64 {
    if total == 0 {
        0.0
    } else {
        part as f64 / total as f64 * 100.0
    }
}

fn detailed_shares<T>(states: &[(&'static str, T)], total: u128) -> Vec<StateShare>
where
    T: Copy + Into<u128>,
{
    states
        .iter()
        .map(|(state, v)| StateShare {
            state,
            share: safe_pct((*v).into(), total),
        })
        .collect()
}

/// Mirrors `cpu_sup`'s `cpu_util_rel/3`: the bare (`false, false`) aggregate.
/// Sums busy and total jiffies across all CPUs and returns `{all, BRel,
/// 100-BRel, []}`.
fn rel_aggregate(deltas: &[CpuDelta]) -> UtilDesc {
    let mut busy = 0u128;
    let mut total = 0u128;
    for d in deltas {
        let b = state_sum(&d.busy);
        let nb = state_sum(&d.non_busy);
        busy += b;
        total += b + nb;
    }
    let brel = safe_pct(busy, total);
    UtilDesc {
        cpu: UtilCpus::All,
        busy: UtilValue::Summed(brel),
        non_busy: UtilValue::Summed(100.0 - brel),
    }
}

/// Mirrors `cpu_util_rel/3` `(true, false)`: detailed aggregate over all CPUs.
/// OTP folds all CPUs' per-state busy/non-busy counts together
/// (`cpu_util_rel_det`'s `state_list_add`) then divides each summed state by
/// the grand total.
fn rel_aggregate_detailed(deltas: &[CpuDelta]) -> UtilDesc {
    // Sum each state across CPUs, preserving the canonical state order.
    let busy_order = ["soft_irq", "hard_irq", "kernel", "nice_user", "user"];
    let non_busy_order = ["steal", "idle", "wait"];
    let sum_state = |order: &[&'static str],
                     pick: &dyn Fn(&CpuDelta) -> &Vec<(&'static str, u64)>| {
        order
            .iter()
            .map(|&name| {
                let v: u128 = deltas
                    .iter()
                    .flat_map(|d| pick(d).iter())
                    .filter(|(s, _)| *s == name)
                    .map(|(_, v)| u128::from(*v))
                    .sum();
                (name, v)
            })
            .collect::<Vec<_>>()
    };
    let busy = sum_state(&busy_order, &|d| &d.busy);
    let non_busy = sum_state(&non_busy_order, &|d| &d.non_busy);
    let total = state_sum(&busy) + state_sum(&non_busy);
    // The detailed aggregate's `Cpus` field is the list of every CPU's index
    // (OTP's `cpu_util_rel_det` folds `cpu = [Cpu|CpuAcc]`), ascending. Not
    // `all` -- that shape is reserved for the bare (non-detailed) aggregate.
    let cpu_ids = deltas.iter().map(|d| d.cpu).collect();
    UtilDesc {
        cpu: UtilCpus::Many(cpu_ids),
        busy: UtilValue::Detailed(detailed_shares(&busy, total)),
        non_busy: UtilValue::Detailed(detailed_shares(&non_busy, total)),
    }
}

/// Mirrors `cpu_util_rel/3` `(false, true)`: per-CPU summed.
fn rel_per_cpu(deltas: &[CpuDelta]) -> Vec<UtilDesc> {
    deltas
        .iter()
        .map(|d| {
            let busy = state_sum(&d.busy);
            let total = busy + state_sum(&d.non_busy);
            let brel = safe_pct(busy, total);
            UtilDesc {
                cpu: UtilCpus::One(d.cpu),
                busy: UtilValue::Summed(brel),
                non_busy: UtilValue::Summed(safe_pct(state_sum(&d.non_busy), total)),
            }
        })
        .collect()
}

/// Mirrors `cpu_util_rel/3` `(true, true)`: per-CPU detailed.
fn rel_per_cpu_detailed(deltas: &[CpuDelta]) -> Vec<UtilDesc> {
    deltas
        .iter()
        .map(|d| {
            let total = state_sum(&d.busy) + state_sum(&d.non_busy);
            UtilDesc {
                cpu: UtilCpus::One(d.cpu),
                busy: UtilValue::Detailed(detailed_shares(&d.busy, total)),
                non_busy: UtilValue::Detailed(detailed_shares(&d.non_busy, total)),
            }
        })
        .collect()
}

/// The shape `util/1` returns: a single `util_desc()` (bare / detailed) or a
/// list of them (per_cpu).
#[derive(Debug, Clone, PartialEq)]
pub enum UtilResult {
    /// One descriptor (no `per_cpu`).
    One(UtilDesc),
    /// One descriptor per CPU (`per_cpu`).
    PerCpu(Vec<UtilDesc>),
}

/// Compute `util_rel` for a new/old snapshot pair and the option flags.
/// Pure (no global state) so the percentage math is unit-testable against a
/// captured snapshot pair.
pub fn util_rel(new: &[CpuStat], old: &[CpuStat], detailed: bool, per_cpu: bool) -> UtilResult {
    let deltas = diff(new, old);
    match (detailed, per_cpu) {
        (false, false) => UtilResult::One(rel_aggregate(&deltas)),
        (true, false) => UtilResult::One(rel_aggregate_detailed(&deltas)),
        (false, true) => UtilResult::PerCpu(rel_per_cpu(&deltas)),
        (true, true) => UtilResult::PerCpu(rel_per_cpu_detailed(&deltas)),
    }
}

/// Read `/proc/stat`, diff against the current VM's previous snapshot, and
/// return the utilization result. The first call after VM start diffs against
/// an empty old snapshot ("since boot", matching OTP's documented priming
/// value).
///
/// Returns `None` on a `/proc/stat` read failure / non-Linux host so the BIF
/// can emit OTP's `dummy_reply({?util,_,_}) = {all, 0, 0, []}`.
pub fn sample(detailed: bool, per_cpu: bool) -> Option<UtilResult> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let new = proc::read_proc_stat().ok()?;
    Some(sample_snapshot(new, detailed, per_cpu))
}

/// Read `/proc/stat` and advance a caller-owned previous sample.
///
/// The interpreter uses this path for `cpu_sup:util/0,1`, because OTP keeps a
/// separate delta window for each calling process. Keeping the sample on the
/// interpreter process also makes process exit reclaim it without a side
/// registry or monitor callback.
#[doc(hidden)]
pub fn sample_with_previous(
    previous: &mut std::sync::Arc<[CpuStat]>,
    detailed: bool,
    per_cpu: bool,
) -> Option<UtilResult> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let new = proc::read_proc_stat().ok()?;
    Some(sample_snapshot_with_previous(
        new, previous, detailed, per_cpu,
    ))
}

/// Advance a caller-owned sample using already parsed counters.
///
/// This is the deterministic counterpart to [`sample_with_previous`].
#[doc(hidden)]
pub fn sample_snapshot_with_previous(
    new: Vec<CpuStat>,
    previous: &mut std::sync::Arc<[CpuStat]>,
    detailed: bool,
    per_cpu: bool,
) -> UtilResult {
    let new = std::sync::Arc::<[CpuStat]>::from(new);
    let old = std::mem::replace(previous, new.clone());
    util_rel(&new, &old, detailed, per_cpu)
}

/// Sample a supplied `/proc/stat` parse result through the current VM state.
///
/// This follows the same baseline transition as [`sample`] without depending
/// on host timing.
pub fn sample_snapshot(new: Vec<CpuStat>, detailed: bool, per_cpu: bool) -> UtilResult {
    dreamvm_resources::vm_settings::with_current_os_monitor(|state| {
        let new = std::sync::Arc::<[CpuStat]>::from(new);
        let old = state.replace_cpu_snapshot(new.clone());
        util_rel(&new, &old, detailed, per_cpu)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cpu(id: u64, user: u64, kernel: u64, idle: u64) -> CpuStat {
        CpuStat {
            id,
            user,
            kernel,
            idle,
            ..CpuStat::default()
        }
    }

    fn sampled_busy(user: u64, idle: u64) -> f64 {
        let UtilResult::One(desc) = sample_snapshot(vec![cpu(0, user, 0, idle)], false, false)
        else {
            panic!("aggregate sample must return one descriptor")
        };
        let UtilValue::Summed(value) = desc.busy else {
            panic!("plain aggregate must return a summed busy value")
        };
        value
    }

    #[test]
    fn standalone_sampling_fallback_is_thread_local() {
        let first_thread = std::thread::spawn(|| {
            assert!((sampled_busy(100, 900) - 10.0).abs() < 1e-9);
            assert!((sampled_busy(200, 1_800) - 10.0).abs() < 1e-9);
        });
        first_thread.join().expect("first sampler thread succeeds");

        let second_thread = std::thread::spawn(|| {
            assert!((sampled_busy(800, 200) - 80.0).abs() < 1e-9);
        });
        second_thread
            .join()
            .expect("second sampler thread succeeds");
    }

    #[test]
    fn busy_plus_non_busy_sums_to_100_on_the_aggregate() {
        // Old: 100 user, 100 kernel, 800 idle. New: +100 user, +100 kernel,
        // +800 idle -> half the new jiffies are busy (200 of 1000... wait:
        // busy delta = 100+100 = 200, non_busy delta = 800, total = 1000).
        let old = vec![cpu(0, 100, 100, 800)];
        let new = vec![cpu(0, 200, 200, 1600)];
        let UtilResult::One(d) = util_rel(&new, &old, false, false) else {
            panic!("bare util is a single desc");
        };
        let (UtilValue::Summed(b), UtilValue::Summed(nb)) = (d.busy, d.non_busy) else {
            panic!("bare util has summed values");
        };
        // busy delta 200, total 1000 -> 20%.
        assert!((b - 20.0).abs() < 1e-9, "busy {b} expected 20");
        assert!((nb - 80.0).abs() < 1e-9, "non_busy {nb} expected 80");
        assert!((b + nb - 100.0).abs() < 1e-9, "busy + non_busy == 100");
    }

    #[test]
    fn detailed_aggregate_state_atoms_match_otp_set_and_order() {
        let old = vec![cpu(0, 0, 0, 0)];
        let new = vec![cpu(0, 50, 30, 920)];
        let UtilResult::One(d) = util_rel(&new, &old, true, false) else {
            panic!("detailed util is a single desc");
        };
        let UtilValue::Detailed(busy) = &d.busy else {
            panic!("detailed busy is a share list");
        };
        let busy_states: Vec<&str> = busy.iter().map(|s| s.state).collect();
        // OTP prepend order: soft_irq, hard_irq, kernel, nice_user, user.
        assert_eq!(
            busy_states,
            ["soft_irq", "hard_irq", "kernel", "nice_user", "user"]
        );
        let UtilValue::Detailed(non_busy) = &d.non_busy else {
            panic!("detailed non_busy is a share list");
        };
        let non_busy_states: Vec<&str> = non_busy.iter().map(|s| s.state).collect();
        assert_eq!(non_busy_states, ["steal", "idle", "wait"]);
        // Shares across all states sum to 100 (total 1000 jiffies).
        let total: f64 = busy.iter().chain(non_busy).map(|s| s.share).sum();
        assert!(
            (total - 100.0).abs() < 1e-9,
            "all shares sum to 100, got {total}"
        );
        // user = 50/1000 = 5%, kernel = 30/1000 = 3%, idle = 920/1000 = 92%.
        let user = busy.iter().find(|s| s.state == "user").unwrap().share;
        assert!((user - 5.0).abs() < 1e-9);
    }

    #[test]
    fn detailed_aggregate_cpus_field_is_the_index_list_not_all() {
        // OTP's cpu_util_rel(_, true, false) folds `cpu = [Cpu|CpuAcc]`, so the
        // detailed *aggregate* util_desc carries the ascending list of every
        // CPU's index ([0,1,...]) in the Cpus slot -- NOT the atom `all`. The
        // atom `all` is reserved for the bare (non-detailed) aggregate.
        // Verified against the live OTP 29.0.5 oracle (util([detailed]) =>
        // {[0,1,...,31], ...}).
        let old = vec![cpu(0, 0, 0, 0), cpu(1, 0, 0, 0), cpu(2, 0, 0, 0)];
        let new = vec![cpu(0, 10, 0, 90), cpu(1, 10, 0, 90), cpu(2, 10, 0, 90)];
        let UtilResult::One(d) = util_rel(&new, &old, true, false) else {
            panic!("detailed aggregate is a single desc");
        };
        assert_eq!(
            d.cpu,
            UtilCpus::Many(vec![0, 1, 2]),
            "detailed aggregate Cpus is the ascending CPU-index list, got {:?}",
            d.cpu
        );
    }

    #[test]
    fn bare_aggregate_cpus_field_is_the_atom_all() {
        // Contrast: the bare (false,false) aggregate's Cpus slot is `all`
        // (OTP's cpu_util_rel(_, false, false) -> {all, BRel, 100-BRel, []}).
        let old = vec![cpu(0, 0, 0, 0), cpu(1, 0, 0, 0)];
        let new = vec![cpu(0, 10, 0, 90), cpu(1, 10, 0, 90)];
        let UtilResult::One(d) = util_rel(&new, &old, false, false) else {
            panic!("bare aggregate is a single desc");
        };
        assert_eq!(d.cpu, UtilCpus::All, "bare aggregate Cpus is `all`");
    }

    #[test]
    fn per_cpu_returns_one_desc_per_cpu() {
        let old = vec![cpu(0, 0, 0, 0), cpu(1, 0, 0, 0)];
        let new = vec![cpu(0, 100, 0, 900), cpu(1, 500, 0, 500)];
        let UtilResult::PerCpu(descs) = util_rel(&new, &old, false, true) else {
            panic!("per_cpu util is a list");
        };
        assert_eq!(descs.len(), 2);
        assert_eq!(descs[0].cpu, UtilCpus::One(0));
        assert_eq!(descs[1].cpu, UtilCpus::One(1));
        // cpu0: busy 100 of 1000 = 10%; cpu1: busy 500 of 1000 = 50%.
        let busy = |d: &UtilDesc| match d.busy {
            UtilValue::Summed(b) => b,
            _ => panic!("summed"),
        };
        assert!((busy(&descs[0]) - 10.0).abs() < 1e-9);
        assert!((busy(&descs[1]) - 50.0).abs() < 1e-9);
    }

    #[test]
    fn zero_window_does_not_divide_by_zero() {
        // Two identical snapshots: no jiffies elapsed.
        let snap = vec![cpu(0, 100, 100, 800)];
        let UtilResult::One(d) = util_rel(&snap, &snap, false, false) else {
            panic!("bare");
        };
        let UtilValue::Summed(b) = d.busy else {
            panic!("summed");
        };
        assert_eq!(b, 0.0, "zero window yields 0% busy, not NaN");
    }

    #[test]
    fn aggregate_uses_exact_wide_intermediates_for_host_counters() {
        // OTP folds jiffy counters with arbitrary-precision Erlang integers
        // before converting the ratio to a float. Two maximal per-CPU values
        // therefore remain a 50/50 split instead of overflowing a u64 sum.
        let old = vec![cpu(0, 0, 0, 0), cpu(1, 0, 0, 0)];
        let new = vec![cpu(0, u64::MAX, 0, u64::MAX), cpu(1, u64::MAX, 0, u64::MAX)];
        let UtilResult::One(d) = util_rel(&new, &old, false, false) else {
            panic!("bare")
        };
        let (UtilValue::Summed(busy), UtilValue::Summed(non_busy)) = (d.busy, d.non_busy) else {
            panic!("summed")
        };
        assert!((busy - 50.0).abs() < 1e-9);
        assert!((non_busy - 50.0).abs() < 1e-9);
    }

    #[test]
    fn first_call_diffs_against_empty_old_since_boot() {
        // An empty old snapshot (first call) diffs against zero, i.e. the
        // since-boot totals -- OTP's documented "garbage" first value.
        let new = vec![cpu(0, 300, 0, 700)];
        let UtilResult::One(d) = util_rel(&new, &[], false, false) else {
            panic!("bare");
        };
        let UtilValue::Summed(b) = d.busy else {
            panic!("summed");
        };
        // busy 300 of 1000 = 30%.
        assert!((b - 30.0).abs() < 1e-9, "since-boot busy {b} expected 30");
    }
}
