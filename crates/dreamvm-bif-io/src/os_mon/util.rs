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

use crate::os_mon::proc::CpuStat;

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
/// Mirrors `cpu_sup`'s `cpu_util_diff/2`. Both slices must be sorted by
/// ascending, unique CPU id, as `/proc/stat` lists them; matching walks them
/// in step. `old` is matched by CPU id; a CPU absent from `old` (first call,
/// or a newly onlined CPU) diffs against zero, the clause OTP's
/// `cpu_util_diff` uses when a new CPU appears. Linux counters only ever
/// advance; a counter that steps backwards (iowait and idle occasionally do)
/// contributes no jiffies, so a one-step decrease is `0` as OTP's Linux
/// `val_diff` treats it. OTP's Linux helper reads wide `/proc/stat` counters but
/// transmits 32-bit samples, so it reads a larger decrease as a 32-bit wrap and
/// adds `2^32`. This diff keeps the full-width counters and subtracts with
/// saturation: a wrap at 32 bits is never observed, and any decrease is `0`.
///
/// A CPU whose counters did not advance at all is charged one `user` jiffy,
/// as `cpu_util_diff` does for a caller that samples again immediately. Every
/// CPU therefore has a nonzero window, and its busy and non-busy shares add
/// up to 100%.
pub fn diff(new: &[CpuStat], old: &[CpuStat]) -> Vec<CpuDelta> {
    debug_assert!(
        new.windows(2).all(|w| w[0].id < w[1].id) && old.windows(2).all(|w| w[0].id < w[1].id),
        "CPU snapshots must be sorted by unique ascending id"
    );
    let mut old_idx = 0;
    new.iter()
        .map(|n| {
            while old_idx < old.len() && old[old_idx].id < n.id {
                old_idx += 1;
            }
            let o = if old_idx < old.len() && old[old_idx].id == n.id {
                let stat = old[old_idx];
                old_idx += 1;
                stat
            } else {
                CpuStat::default()
            };
            // Emit order reversed to OTP's prepend order (see CpuDelta docs).
            let mut busy = vec![
                ("soft_irq", n.soft_irq.saturating_sub(o.soft_irq)),
                ("hard_irq", n.hard_irq.saturating_sub(o.hard_irq)),
                ("kernel", n.kernel.saturating_sub(o.kernel)),
                ("nice_user", n.nice_user.saturating_sub(o.nice_user)),
                ("user", n.user.saturating_sub(o.user)),
            ];
            let non_busy = vec![
                ("steal", n.steal.saturating_sub(o.steal)),
                ("idle", n.idle.saturating_sub(o.idle)),
                ("wait", n.io_wait.saturating_sub(o.io_wait)),
            ];
            if busy.iter().chain(&non_busy).all(|(_, v)| *v == 0) {
                busy[4].1 = 1;
            }
            CpuDelta {
                cpu: n.id,
                busy,
                non_busy,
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

/// Percentage of `part` in `total`. [`diff`] charges every unchanged CPU one
/// `user` jiffy, so a sampled window is never empty; the zero guard only
/// covers an empty CPU list, where OTP's own division would fail.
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
    let mut busy_sums = [0u128; 5];
    let mut non_busy_sums = [0u128; 3];
    for d in deltas {
        for (idx, (_, val)) in d.busy.iter().enumerate() {
            if idx < 5 {
                busy_sums[idx] += u128::from(*val);
            }
        }
        for (idx, (_, val)) in d.non_busy.iter().enumerate() {
            if idx < 3 {
                non_busy_sums[idx] += u128::from(*val);
            }
        }
    }
    let busy: Vec<(&'static str, u128)> = busy_order
        .iter()
        .zip(busy_sums)
        .map(|(&name, sum)| (name, sum))
        .collect();
    let non_busy: Vec<(&'static str, u128)> = non_busy_order
        .iter()
        .zip(non_busy_sums)
        .map(|(&name, sum)| (name, sum))
        .collect();
    let total = busy_sums.iter().sum::<u128>() + non_busy_sums.iter().sum::<u128>();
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
///
/// Both snapshots must list their CPUs by unique, ascending id, as
/// [`read_proc_stat`](crate::os_mon::read_proc_stat) guarantees for the host
/// file. Other orders give unspecified shares and fail a debug assertion.
pub fn util_rel(new: &[CpuStat], old: &[CpuStat], detailed: bool, per_cpu: bool) -> UtilResult {
    let deltas = diff(new, old);
    match (detailed, per_cpu) {
        (false, false) => UtilResult::One(rel_aggregate(&deltas)),
        (true, false) => UtilResult::One(rel_aggregate_detailed(&deltas)),
        (false, true) => UtilResult::PerCpu(rel_per_cpu(&deltas)),
        (true, true) => UtilResult::PerCpu(rel_per_cpu_detailed(&deltas)),
    }
}

/// Advance a caller-owned sample using already parsed counters.
///
/// The `cpu_sup` worker keeps one previous sample per calling process, as
/// OTP keeps a separate delta window for each caller; process exit reclaims
/// it without a side registry or monitor callback.
pub(crate) fn sample_snapshot_with_previous(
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
/// This computes CPU utilization across consecutive `/proc/stat` samples without
/// depending on host timing. `new` must list its CPUs by unique, ascending id,
/// as [`util_rel`] requires.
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
        // Verified against the live pinned OTP oracle (util([detailed]) =>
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
    fn unchanged_cpu_is_charged_one_user_jiffy() {
        // OTP's cpu_util_diff charges `user` one tick for a CPU whose
        // counters did not move, so back-to-back calls report that CPU as
        // fully busy in every mode, and busy + non-busy stays 100.
        let old = vec![cpu(0, 100, 100, 800), cpu(1, 100, 100, 800)];
        let new = vec![cpu(0, 100, 100, 800), cpu(1, 200, 100, 1700)];
        let summed = |v: &UtilValue| match v {
            UtilValue::Summed(x) => *x,
            UtilValue::Detailed(_) => panic!("summed"),
        };
        let UtilResult::PerCpu(per_cpu) = util_rel(&new, &old, false, true) else {
            panic!("per_cpu");
        };
        assert_eq!(summed(&per_cpu[0].busy), 100.0);
        assert_eq!(summed(&per_cpu[0].non_busy), 0.0);
        assert!((summed(&per_cpu[1].busy) - 10.0).abs() < 1e-9);

        let UtilResult::One(bare) = util_rel(&old, &old, false, false) else {
            panic!("bare");
        };
        assert_eq!(summed(&bare.busy), 100.0);
        assert_eq!(summed(&bare.non_busy), 0.0);

        let UtilResult::PerCpu(detailed) = util_rel(&old, &old, true, true) else {
            panic!("detailed per_cpu");
        };
        let UtilValue::Detailed(busy) = &detailed[0].busy else {
            panic!("detailed");
        };
        let user = busy.iter().find(|s| s.state == "user").unwrap().share;
        assert_eq!(user, 100.0);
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
    fn a_counter_that_steps_back_contributes_no_jiffies() {
        // `user` steps back one jiffy and `idle` a hundred; only `kernel` advances.
        // A decrease is no work (neither wraps into a 2^32 window), so the delta
        // is the kernel's seven jiffies alone.
        let old = [cpu(0, 100, 10, 1_000)];
        let new = [cpu(0, 99, 17, 900)];
        let [delta] = diff(&new, &old).try_into().expect("one CPU");
        let jiffies = |states: &[(&str, u64)], name: &str| {
            states
                .iter()
                .find(|(state, _)| *state == name)
                .map(|(_, jiffies)| *jiffies)
        };
        assert_eq!(jiffies(&delta.busy, "user"), Some(0));
        assert_eq!(jiffies(&delta.busy, "kernel"), Some(7));
        assert_eq!(jiffies(&delta.non_busy, "idle"), Some(0));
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

// ---------------------------------------------------------------------------
// Portable ETF term shapers and configuration validation for `os_mon` workers
// ---------------------------------------------------------------------------

mod shapers {
    use dreamvm_resources::os_monitor::OsMonitorConfig;
    use erly_etf::{EtfFloat, Term as EtfTerm};
    use erly_symbols::Atom;
    use num_bigint::{BigInt, Sign};
    use num_traits::{One, Zero};

    use crate::os_mon::disksup::{self, DiskUsage};
    use crate::os_mon::proc;
    use crate::os_mon::util::{self, UtilCpus, UtilDesc, UtilResult, UtilValue};

    fn atom(name: &'static str) -> EtfTerm {
        EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("os_mon atom is valid ASCII"))
    }

    fn atom_dyn(name: &str) -> EtfTerm {
        EtfTerm::Atom(Atom::from_utf8(name.as_bytes()).expect("os_mon state atom is valid ASCII"))
    }

    fn integer_term(value: i64) -> EtfTerm {
        i128_integer_term(i128::from(value))
    }

    fn i128_integer_term(value: i128) -> EtfTerm {
        if value >= 0 {
            return u128_integer_term(value.unsigned_abs());
        }
        if let Ok(integer) = i32::try_from(value) {
            return EtfTerm::Integer(integer);
        }
        let bytes = value.unsigned_abs().to_le_bytes();
        let used = bytes
            .iter()
            .rposition(|byte| *byte != 0)
            .map_or(0, |index| index + 1);
        EtfTerm::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Negative,
            digits: bytes[..used].to_vec(),
        })
    }

    fn u128_integer_term(value: u128) -> EtfTerm {
        if let Ok(small) = u8::try_from(value) {
            EtfTerm::SmallInteger(small)
        } else if let Ok(integer) = i32::try_from(value) {
            EtfTerm::Integer(integer)
        } else {
            let bytes = value.to_le_bytes();
            let used = bytes
                .iter()
                .rposition(|byte| *byte != 0)
                .map_or(0, |index| index + 1);
            EtfTerm::BigInt(erly_etf::BigInt {
                sign: erly_etf::Sign::Positive,
                digits: bytes[..used].to_vec(),
            })
        }
    }

    fn float_term(value: f64) -> EtfTerm {
        EtfTerm::Float(EtfFloat::try_from(value).expect("os_mon sample is finite"))
    }

    fn string_term(s: &str) -> EtfTerm {
        list_of(s.bytes().map(EtfTerm::SmallInteger).collect())
    }

    fn kb_to_bytes(kb: u64) -> u128 {
        u128::from(kb) * 1024
    }

    fn mem_pair(key: &'static str, kb: u128) -> EtfTerm {
        let bytes = kb.saturating_mul(1024);
        EtfTerm::Tuple(vec![atom(key), u128_integer_term(bytes)])
    }

    fn list_of(elems: Vec<EtfTerm>) -> EtfTerm {
        if elems.is_empty() {
            EtfTerm::Nil
        } else {
            EtfTerm::List {
                elements: elems,
                tail: Box::new(EtfTerm::Nil),
            }
        }
    }

    fn integer(term: &EtfTerm) -> Option<BigInt> {
        match term {
            EtfTerm::SmallInteger(value) => Some(BigInt::from(*value)),
            EtfTerm::Integer(value) => Some(BigInt::from(*value)),
            EtfTerm::BigInt(value) => {
                let sign = if value.sign == erly_etf::Sign::Negative {
                    Sign::Minus
                } else {
                    Sign::Plus
                };
                Some(BigInt::from_bytes_le(sign, &value.digits))
            }
            _ => None,
        }
    }

    fn positive_integer_scaled(term: &EtfTerm, scale: i64) -> Option<BigInt> {
        let value = integer(term)?;
        if value <= BigInt::zero() {
            return None;
        }
        Some(value * scale)
    }

    fn ratio(term: &EtfTerm) -> Option<f64> {
        let value = match term {
            EtfTerm::SmallInteger(value) => f64::from(*value),
            EtfTerm::Integer(value) => f64::from(*value),
            EtfTerm::BigInt(_) if integer(term)?.is_zero() => 0.0,
            EtfTerm::BigInt(_) if integer(term)?.is_one() => 1.0,
            EtfTerm::BigInt(_) => return None,
            EtfTerm::Float(value) => value.value(),
            _ => return None,
        };
        value
            .is_finite()
            .then_some(value)
            .filter(|v| (0.0..=1.0).contains(v))
    }

    fn time_unit_hz(unit: &EtfTerm) -> Option<BigInt> {
        match unit {
            EtfTerm::Atom(atom) => match atom.as_str() {
                "native" | "perf_counter" => Some(BigInt::from(1_000_000_000_i64)),
                "second" | "seconds" => Some(BigInt::one()),
                "millisecond" | "milli_seconds" => Some(BigInt::from(1_000_i64)),
                "microsecond" | "micro_seconds" => Some(BigInt::from(1_000_000_i64)),
                "nanosecond" | "nano_seconds" => Some(BigInt::from(1_000_000_000_i64)),
                _ => None,
            },
            _ => integer(unit).filter(|value| value > &BigInt::zero()),
        }
    }

    fn disksup_interval_ms(term: &EtfTerm) -> Option<BigInt> {
        if integer(term).is_some() {
            return positive_integer_scaled(term, 60_000);
        }
        let EtfTerm::Tuple(items) = term else {
            return None;
        };
        let [unit, time] = items.as_slice() else {
            return None;
        };
        let time = integer(time)?;
        let hz = time_unit_hz(unit)?;
        let milliseconds = (time * 1_000_i64) / hz;
        if milliseconds <= BigInt::zero() {
            return None;
        }
        Some(milliseconds)
    }

    fn boolean(term: &EtfTerm) -> Option<bool> {
        match term {
            EtfTerm::Atom(atom) if atom.as_str() == "true" => Some(true),
            EtfTerm::Atom(atom) if atom.as_str() == "false" => Some(false),
            _ => None,
        }
    }

    /// Raw `os_mon` application-environment values visible to the native service.
    #[derive(Default)]
    pub struct OsMonitorEnv {
        /// `start_cpu_sup` application value.
        pub start_cpu_sup: Option<EtfTerm>,
        /// `start_memsup` application value.
        pub start_memsup: Option<EtfTerm>,
        /// `start_disksup` application value.
        pub start_disksup: Option<EtfTerm>,
        /// `memory_check_interval` application value.
        pub memory_check_interval: Option<EtfTerm>,
        /// `memsup_helper_timeout` application value.
        pub memsup_helper_timeout: Option<EtfTerm>,
        /// `system_memory_high_watermark` application value.
        pub system_memory_high_watermark: Option<EtfTerm>,
        /// `process_memory_high_watermark` application value.
        pub process_memory_high_watermark: Option<EtfTerm>,
        /// `memsup_system_only` application value.
        pub memsup_system_only: Option<EtfTerm>,
        /// `disk_space_check_interval` application value.
        pub disk_space_check_interval: Option<EtfTerm>,
        /// `disk_almost_full_threshold` application value.
        pub disk_almost_full_threshold: Option<EtfTerm>,
    }

    /// Validate application environment with OTP's per-key fallback behavior.
    /// Invalid values are ignored in favor of that key's default.
    #[must_use]
    pub fn config_from_env(env: OsMonitorEnv) -> OsMonitorConfig {
        let mut config = OsMonitorConfig::default();
        if let Some(value) = env.start_cpu_sup.as_ref().and_then(boolean) {
            config.start_cpu_sup = value;
        }
        if let Some(value) = env.start_memsup.as_ref().and_then(boolean) {
            config.start_memsup = value;
        }
        if let Some(value) = env.start_disksup.as_ref().and_then(boolean) {
            config.start_disksup = value;
        }
        if let Some(value) = env
            .memory_check_interval
            .as_ref()
            .and_then(|value| positive_integer_scaled(value, 60_000))
        {
            config.memsup_check_interval_ms = value;
        }
        if let Some(value) = env
            .memsup_helper_timeout
            .as_ref()
            .and_then(|value| positive_integer_scaled(value, 1))
        {
            config.memsup_helper_timeout_seconds = value;
        }
        if let Some(value) = env.system_memory_high_watermark.as_ref().and_then(ratio) {
            config.sysmem_high_watermark = value;
        }
        if let Some(value) = env.process_memory_high_watermark.as_ref().and_then(ratio) {
            config.procmem_high_watermark = value;
        }
        if let Some(value) = env.memsup_system_only.as_ref().and_then(boolean) {
            config.memsup_system_only = value;
        }
        if let Some(value) = env
            .disk_space_check_interval
            .as_ref()
            .and_then(disksup_interval_ms)
        {
            config.disksup_check_interval_ms = value;
        }
        if let Some(value) = env.disk_almost_full_threshold.as_ref().and_then(ratio) {
            config.disksup_almost_full_percent = (value * 100.0).round() as i64;
        }
        config
    }

    /// Read and shape the current extended system-memory sample.
    #[must_use]
    pub fn memsup_system_memory_data() -> EtfTerm {
        let Some(mi) = read_meminfo_opt() else {
            return EtfTerm::Nil;
        };
        let mut pairs = Vec::with_capacity(8);
        if let Some(v) = mi.total {
            pairs.push(mem_pair("total_memory", u128::from(v)));
        }
        if let Some(v) = mi.free {
            pairs.push(mem_pair("free_memory", u128::from(v)));
        }
        if let Some(v) = mi.available {
            pairs.push(mem_pair("available_memory", u128::from(v)));
        }
        if let Some(v) = mi.buffers {
            pairs.push(mem_pair("buffered_memory", u128::from(v)));
        }
        match (mi.cached, mi.sreclaimable) {
            (Some(c), Some(s)) => {
                pairs.push(mem_pair("cached_memory", u128::from(c) + u128::from(s)));
            }
            (Some(c), None) => pairs.push(mem_pair("cached_memory", u128::from(c))),
            (None, Some(s)) => pairs.push(mem_pair("cached_memory", u128::from(s))),
            (None, None) => {}
        }
        if let Some(v) = mi.swap_total {
            pairs.push(mem_pair("total_swap", u128::from(v)));
        }
        if let Some(v) = mi.swap_free {
            pairs.push(mem_pair("free_swap", u128::from(v)));
        }
        if let Some(v) = mi.total {
            pairs.push(mem_pair("system_total_memory", u128::from(v)));
        }
        list_of(pairs)
    }

    /// The `{Total, Allocated}` byte pair from `/proc/meminfo`, matching
    /// `memsup`'s `get_basic_mem`. `None` when memory cannot be read.
    #[must_use]
    pub fn memory_total_alloc_bytes() -> Option<(u128, u128)> {
        basic_memory_bytes(&read_meminfo_opt()?)
    }

    /// `get_basic_mem` on Linux reads the physical and available page counts
    /// from `sysconf`, which report `MemTotal` and `MemFree`, so allocated
    /// memory includes the page cache. `None` when either field is missing.
    fn basic_memory_bytes(mi: &proc::MemInfo) -> Option<(u128, u128)> {
        let total_kb = mi.total?;
        let used_kb = total_kb.saturating_sub(mi.free?);
        Some((kb_to_bytes(total_kb), kb_to_bytes(used_kb)))
    }

    /// Build the `memsup:get_memory_data/0` result `{Total, Allocated, Worst}`.
    ///
    /// `worst` is the `{Pid, Bytes}` process sample, or `None` when
    /// `memsup_system_only` is set and `Worst` is `undefined`. When memory
    /// cannot be read the result is OTP's unavailable tuple, which memsup
    /// builds in its own process: `{0, 0, {Worker, 0}}`, or `{0, 0, undefined}`
    /// for a system-only configuration.
    #[must_use]
    pub fn memsup_memory_data_tuple(worst: Option<EtfTerm>, worker: EtfTerm) -> EtfTerm {
        memory_data_tuple(memory_total_alloc_bytes(), worst, worker)
    }

    fn memory_data_tuple(
        sample: Option<(u128, u128)>,
        worst: Option<EtfTerm>,
        worker: EtfTerm,
    ) -> EtfTerm {
        let (total, alloc, worst) = match (sample, worst) {
            (Some((total, alloc)), Some(worst)) => (total, alloc, worst),
            (Some((total, alloc)), None) => (total, alloc, atom("undefined")),
            (None, Some(_)) => (0, 0, EtfTerm::Tuple(vec![worker, integer_term(0)])),
            (None, None) => (0, 0, atom("undefined")),
        };
        EtfTerm::Tuple(vec![
            u128_integer_term(total),
            u128_integer_term(alloc),
            worst,
        ])
    }

    fn read_meminfo_opt() -> Option<proc::MemInfo> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        proc::read_meminfo().ok()
    }

    fn util_value_term(v: &UtilValue) -> EtfTerm {
        match v {
            UtilValue::Summed(pct) => float_term(*pct),
            UtilValue::Detailed(shares) => list_of(
                shares
                    .iter()
                    .map(|s| EtfTerm::Tuple(vec![atom_dyn(s.state), float_term(s.share)]))
                    .collect(),
            ),
        }
    }

    fn util_desc_term(d: &UtilDesc) -> EtfTerm {
        let cpus = match &d.cpu {
            UtilCpus::All => atom("all"),
            UtilCpus::Many(ids) => list_of(
                ids.iter()
                    .map(|id| u128_integer_term(u128::from(*id)))
                    .collect(),
            ),
            UtilCpus::One(id) => u128_integer_term(u128::from(*id)),
        };
        EtfTerm::Tuple(vec![
            cpus,
            util_value_term(&d.busy),
            util_value_term(&d.non_busy),
            EtfTerm::Nil,
        ])
    }

    fn util_dummy() -> EtfTerm {
        EtfTerm::Tuple(vec![
            atom("all"),
            integer_term(0),
            integer_term(0),
            EtfTerm::Nil,
        ])
    }

    fn util_result_term(r: &UtilResult) -> EtfTerm {
        match r {
            UtilResult::One(d) => util_desc_term(d),
            UtilResult::PerCpu(ds) => list_of(ds.iter().map(util_desc_term).collect()),
        }
    }

    /// Answer the `cpu_sup` worker's `{util, Detailed, PerCpu}` request
    /// against a calling process's previous sample. OTP's `cpu_sup:util/1`
    /// validates the option list before the request reaches the worker.
    ///
    /// Off Linux the result is OTP's unavailable value `{all, 0, 0, []}`.
    /// When `/proc/stat` cannot be read or holds no usable rows, OTP's port
    /// sends nothing and its measurement server times out, so the reply is
    /// `{error, timeout}` and the caller's previous sample is kept.
    #[doc(hidden)]
    pub fn cpu_sup_util_for_process(
        detailed: bool,
        per_cpu: bool,
        previous: &mut std::sync::Arc<[crate::os_mon::CpuStat]>,
    ) -> EtfTerm {
        let sample = cfg!(target_os = "linux").then(proc::read_proc_stat);
        util_reply(sample, previous, detailed, per_cpu)
    }

    fn util_reply(
        sample: Option<std::io::Result<Vec<crate::os_mon::CpuStat>>>,
        previous: &mut std::sync::Arc<[crate::os_mon::CpuStat]>,
        detailed: bool,
        per_cpu: bool,
    ) -> EtfTerm {
        match sample {
            Some(Ok(new)) => util_result_term(&util::sample_snapshot_with_previous(
                new, previous, detailed, per_cpu,
            )),
            Some(Err(_)) => EtfTerm::Tuple(vec![atom("error"), atom("timeout")]),
            None => util_dummy(),
        }
    }

    fn disk_data_tuple(u: &DiskUsage) -> EtfTerm {
        EtfTerm::Tuple(vec![
            string_term(&u.id),
            u128_integer_term(u.total_kib),
            u128_integer_term(u128::from(u.capacity)),
        ])
    }

    fn disk_info_tuple(u: &DiskUsage) -> EtfTerm {
        EtfTerm::Tuple(vec![
            string_term(&u.id),
            u128_integer_term(u.total_kib),
            i128_integer_term(u.available_kib),
            u128_integer_term(u128::from(u.capacity)),
        ])
    }

    /// Read local filesystems and shape the cached `disksup` data value.
    #[must_use]
    pub fn disksup_disk_data() -> EtfTerm {
        let disks = disksup::enumerate_local_disks();
        disksup_disk_data_from(&disks)
    }

    /// Shape cached disk data from an already collected filesystem sample.
    #[must_use]
    pub fn disksup_disk_data_from(disks: &[DiskUsage]) -> EtfTerm {
        if disks.is_empty() {
            return list_of(vec![EtfTerm::Tuple(vec![
                string_term("none"),
                integer_term(0),
                integer_term(0),
            ])]);
        }
        list_of(disks.iter().map(disk_data_tuple).collect())
    }

    /// Read local filesystems and shape the immediate `get_disk_info/0` value.
    #[must_use]
    pub fn disksup_disk_info() -> EtfTerm {
        let disks = disksup::enumerate_local_disks();
        disksup_disk_info_from(&disks)
    }

    /// Shape immediate disk info from an already collected filesystem sample. A scan
    /// that found no filesystem answers `[{"", 0, 0, 0}]`, as the running service's
    /// aggregate request does.
    #[must_use]
    pub fn disksup_disk_info_from(disks: &[DiskUsage]) -> EtfTerm {
        if disks.is_empty() {
            // The running service forwards an empty path for the aggregate request and
            // `dummy_reply({get_disk_info, Path})` echoes it; `"none"` belongs to the
            // reply of a service that is not running.
            return list_of(vec![EtfTerm::Tuple(vec![
                string_term(""),
                integer_term(0),
                integer_term(0),
                integer_term(0),
            ])]);
        }
        list_of(disks.iter().map(disk_info_tuple).collect())
    }

    /// Shape the immediate `get_disk_info/1` value for one filesystem path.
    #[must_use]
    pub fn disksup_disk_info_path(path: &str) -> EtfTerm {
        let usage = disksup::statvfs_usage(std::path::Path::new(path)).ok();
        disksup_disk_info_path_from(path, usage.as_ref())
    }

    /// Shape one path's disk info from an already completed `statvfs` call.
    #[must_use]
    pub fn disksup_disk_info_path_from(path: &str, usage: Option<&DiskUsage>) -> EtfTerm {
        match usage {
            Some(usage) => list_of(vec![disk_info_tuple(usage)]),
            None => list_of(vec![EtfTerm::Tuple(vec![
                string_term(path),
                integer_term(0),
                integer_term(0),
                integer_term(0),
            ])]),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn basic_memory_allocated_is_total_minus_free() {
            let mi = proc::parse_meminfo(
                "MemTotal: 16384000 kB\nMemFree: 2048000 kB\nMemAvailable: 9000000 kB\n",
            );
            assert_eq!(
                basic_memory_bytes(&mi),
                Some((16_384_000 * 1024, (16_384_000 - 2_048_000) * 1024))
            );
        }

        /// Basic and extended memory views shape the same observed kilobytes the same
        /// way: a total past `i64::MAX` bytes is exact in both, not clamped in one.
        #[test]
        fn basic_memory_is_exact_past_the_signed_byte_range() {
            let mi = proc::parse_meminfo(&format!("MemTotal: {} kB\nMemFree: 0 kB\n", u64::MAX));
            let bytes = u128::from(u64::MAX) * 1024;
            assert_eq!(basic_memory_bytes(&mi), Some((bytes, bytes)));
            assert_eq!(
                memory_data_tuple(basic_memory_bytes(&mi), None, atom("worker")),
                EtfTerm::Tuple(vec![
                    u128_integer_term(bytes),
                    u128_integer_term(bytes),
                    atom("undefined"),
                ])
            );
        }

        #[test]
        fn an_empty_aggregate_scan_answers_the_empty_path_like_the_running_service() {
            assert_eq!(
                disksup_disk_info_from(&[]),
                list_of(vec![EtfTerm::Tuple(vec![
                    string_term(""),
                    integer_term(0),
                    integer_term(0),
                    integer_term(0),
                ])])
            );
        }

        #[test]
        fn basic_memory_needs_total_and_free() {
            let no_total = proc::parse_meminfo("MemFree: 10 kB\nMemAvailable: 20 kB\n");
            assert_eq!(basic_memory_bytes(&no_total), None);
            let no_free = proc::parse_meminfo("MemTotal: 10 kB\nMemAvailable: 5 kB\n");
            assert_eq!(basic_memory_bytes(&no_free), None);
        }

        #[test]
        fn unavailable_memory_follows_the_system_only_setting() {
            let worker = atom("worker");
            let worst = EtfTerm::Tuple(vec![atom("pid"), integer_term(7)]);
            let tuple = |items: Vec<EtfTerm>| EtfTerm::Tuple(items);
            assert_eq!(
                memory_data_tuple(None, Some(worst.clone()), worker.clone()),
                tuple(vec![
                    integer_term(0),
                    integer_term(0),
                    tuple(vec![worker.clone(), integer_term(0)]),
                ])
            );
            assert_eq!(
                memory_data_tuple(None, None, worker.clone()),
                tuple(vec![integer_term(0), integer_term(0), atom("undefined")])
            );
            assert_eq!(
                memory_data_tuple(Some((10, 4)), Some(worst.clone()), worker),
                tuple(vec![integer_term(10), integer_term(4), worst])
            );
        }

        #[test]
        fn util_read_failure_replies_timeout_and_keeps_the_baseline() {
            let cpu = |id, user| crate::os_mon::CpuStat {
                id,
                user,
                idle: 100,
                ..Default::default()
            };
            let mut previous: std::sync::Arc<[crate::os_mon::CpuStat]> =
                std::sync::Arc::from(vec![cpu(0, 10)]);
            let failed = std::io::Error::new(std::io::ErrorKind::InvalidData, "empty");
            assert_eq!(
                util_reply(Some(Err(failed)), &mut previous, false, false),
                EtfTerm::Tuple(vec![atom("error"), atom("timeout")])
            );
            assert_eq!(previous[0].user, 10, "a failed read keeps the baseline");
            assert_eq!(
                util_reply(None, &mut previous, false, false),
                EtfTerm::Tuple(vec![
                    atom("all"),
                    integer_term(0),
                    integer_term(0),
                    EtfTerm::Nil
                ])
            );
            let reply = util_reply(Some(Ok(vec![cpu(0, 110)])), &mut previous, false, false);
            let EtfTerm::Tuple(desc) = &reply else {
                panic!("a sample is a util_desc");
            };
            assert_eq!(desc[0], atom("all"));
            assert_eq!(previous[0].user, 110, "a sample advances the baseline");
        }

        #[test]
        fn cpu_ids_encode_as_unsigned_integers() {
            let desc = UtilDesc {
                cpu: UtilCpus::One(u64::MAX),
                busy: UtilValue::Summed(0.0),
                non_busy: UtilValue::Summed(100.0),
            };
            let term = util_desc_term(&desc);
            let EtfTerm::Tuple(fields) = &term else {
                panic!("util_desc is a tuple");
            };
            assert_eq!(fields[0], u128_integer_term(u128::from(u64::MAX)));
            assert_ne!(fields[0], integer_term(-1));
        }

        #[test]
        fn application_environment_uses_otp_units_and_defaults() {
            let config = config_from_env(OsMonitorEnv {
                start_cpu_sup: Some(atom("false")),
                memory_check_interval: Some(integer_term(3)),
                system_memory_high_watermark: Some(float_term(0.429)),
                disk_space_check_interval: Some(EtfTerm::Tuple(vec![
                    atom("second"),
                    integer_term(9),
                ])),
                disk_almost_full_threshold: Some(float_term(0.275)),
                ..OsMonitorEnv::default()
            });
            assert!(!config.start_cpu_sup);
            assert_eq!(config.memsup_check_interval_ms.to_string(), "180000");
            assert_eq!(config.sysmem_high_watermark, 0.429);
            assert_eq!(config.disksup_check_interval_ms.to_string(), "9000");
            assert_eq!(config.disksup_almost_full_percent, 28);

            let defaults = config_from_env(OsMonitorEnv {
                memory_check_interval: Some(integer_term(0)),
                disk_almost_full_threshold: Some(float_term(1.1)),
                ..OsMonitorEnv::default()
            });
            assert_eq!(defaults.memsup_check_interval_ms.to_string(), "60000");
            assert_eq!(defaults.disksup_almost_full_percent, 80);
        }

        #[test]
        fn metric_values_keep_exact_bignums() {
            let kib = u128::from(u64::MAX) * 2;
            let cached = mem_pair("cached_memory", kib);
            let EtfTerm::Tuple(pair) = &cached else {
                panic!("memory pair is a tuple");
            };
            assert_eq!(integer(&pair[1]), Some(BigInt::from(kib) * 1024_u16));

            let disk = DiskUsage {
                id: "/huge".to_string(),
                total_kib: kib,
                available_kib: i128::from(u64::MAX) + 1,
                capacity: 50,
            };
            let info = disk_info_tuple(&disk);
            let EtfTerm::Tuple(fields) = &info else {
                panic!("disk info is a tuple");
            };
            assert_eq!(integer(&fields[1]), Some(BigInt::from(disk.total_kib)));
            assert_eq!(integer(&fields[2]), Some(BigInt::from(disk.available_kib)));

            let overrun =
                disksup::usage_from_statvfs("/full".into(), 100, 10, (-5_i64) as u64, 1024);
            let overrun_info = disk_info_tuple(&overrun);
            let EtfTerm::Tuple(overrun_fields) = &overrun_info else {
                panic!("disk info is a tuple");
            };
            assert_eq!(integer(&overrun_fields[2]), Some(BigInt::from(-5)));
            assert_eq!(integer(&overrun_fields[3]), Some(BigInt::from(106)));
        }
    }
}

pub use shapers::{
    OsMonitorEnv, config_from_env, cpu_sup_util_for_process, disksup_disk_data,
    disksup_disk_data_from, disksup_disk_info, disksup_disk_info_from, disksup_disk_info_path,
    disksup_disk_info_path_from, memory_total_alloc_bytes, memsup_memory_data_tuple,
    memsup_system_memory_data,
};
