//! Integration tests for `erly_trace::continuous::SlackGatedProfiler`,
//! scheduler idle-slack gating, saturation throttling, profiler report bridges,
//! and observer-effect budget verification.

#![cfg(feature = "profilers")]
#![allow(missing_docs)]

use erly_symbols::{Atom, Mfa};
use erly_trace::continuous::{
    AdmissionDecision, ContinuousSample, ProfilerKind, SlackGateConfig, SlackGatedProfiler,
};
use erly_trace::msacc::{MsaccCounter, MsaccState};

fn sample_mfa(name: &'static str) -> Mfa {
    Mfa::new(Atom::known("demo_mod"), Atom::known(name), 1)
}

#[test]
fn slack_gating_admits_under_idle_slack_and_throttles_when_busy_or_saturated() {
    let mut profiler = SlackGatedProfiler::new(SlackGateConfig {
        min_idle_slack_per_mille: 200,
        max_overhead_ns_per_window: 50_000, // 50 us per 10 ms = 50 bps
        window_duration_ns: 10_000_000,
        ring_capacity: 64,
    });

    // 1. Low idle slack (< 200 per-mille) must throttle cleanly without recording sample.
    let low_slack = profiler.record_sample(
        1_000_000,
        120,
        ContinuousSample {
            kind: ProfilerKind::Cprof,
            timestamp_ns: 1_000_000,
            mfa: Some(sample_mfa("hot")),
            duration_ns: 1_000,
            calls: 1,
            msacc_state: None,
            profiler_cost_ns: 500,
        },
    );
    assert_eq!(
        low_slack,
        AdmissionDecision::InsufficientSlack {
            idle_slack_per_mille: 120
        }
    );
    assert_eq!(profiler.throttled_windows(), 1);
    assert_eq!(profiler.dropped_samples(), 1);
    assert!(profiler.samples().is_empty());

    // 2. Sufficient slack admits samples up to max_overhead_ns_per_window (50_000 ns).
    for i in 0..5 {
        let res = profiler.record_sample(
            2_000_000 + i * 1_000,
            400,
            ContinuousSample {
                kind: ProfilerKind::Cprof,
                timestamp_ns: 2_000_000 + i * 1_000,
                mfa: Some(sample_mfa("work")),
                duration_ns: 20_000,
                calls: 3,
                msacc_state: None,
                profiler_cost_ns: 10_000,
            },
        );
        assert_eq!(res, AdmissionDecision::Admitted);
    }
    assert_eq!(profiler.samples().len(), 5);

    // 3. Exceeding window budget triggers OverheadBudgetExhausted.
    let over = profiler.record_sample(
        3_000_000,
        500,
        ContinuousSample {
            kind: ProfilerKind::Eprof,
            timestamp_ns: 3_000_000,
            mfa: Some(sample_mfa("overflow")),
            duration_ns: 10_000,
            calls: 1,
            msacc_state: None,
            profiler_cost_ns: 1_000,
        },
    );
    assert_eq!(
        over,
        AdmissionDecision::OverheadBudgetExhausted {
            window_overhead_ns: 50_000
        }
    );
    assert_eq!(profiler.dropped_samples(), 2);

    // 4. Rolling into the next 10 ms window resets overhead budget with zero loss under slack.
    let next_win = profiler.record_sample(
        11_000_000,
        350,
        ContinuousSample {
            kind: ProfilerKind::Eprof,
            timestamp_ns: 11_000_000,
            mfa: Some(sample_mfa("work")),
            duration_ns: 40_000,
            calls: 2,
            msacc_state: None,
            profiler_cost_ns: 5_000,
        },
    );
    assert_eq!(next_win, AdmissionDecision::Admitted);

    let report = profiler.observer_effect_report(21_000_000);
    assert_eq!(report.admitted_samples, 6);
    assert_eq!(report.dropped_samples, 2);
    assert_eq!(report.total_profiler_cost_ns, 55_000);
    // 55_000 ns / 20_000_000 ns = 27.5 bps -> <= 100 bps (1%) observer-effect budget!
    assert!(
        report.within_budget(100),
        "observer effect {} bps exceeded 100 bps budget",
        report.measured_overhead_bps
    );
}

#[test]
fn profiler_bridges_msacc_cprof_eprof_and_fprof_reports_within_100_bps() {
    let mut profiler = SlackGatedProfiler::new(SlackGateConfig::default());

    assert_eq!(
        profiler.record_sample(
            0,
            600,
            ContinuousSample {
                kind: ProfilerKind::Msacc,
                timestamp_ns: 0,
                mfa: None,
                duration_ns: 120_000,
                calls: 0,
                msacc_state: Some(MsaccState::Emulator),
                profiler_cost_ns: 1_000,
            }
        ),
        AdmissionDecision::Admitted
    );
    assert_eq!(
        profiler.record_sample(
            1_000_000,
            600,
            ContinuousSample {
                kind: ProfilerKind::Cprof,
                timestamp_ns: 1_000_000,
                mfa: Some(sample_mfa("compute")),
                duration_ns: 50_000,
                calls: 7,
                msacc_state: None,
                profiler_cost_ns: 1_000,
            }
        ),
        AdmissionDecision::Admitted
    );
    assert_eq!(
        profiler.record_sample(
            2_000_000,
            600,
            ContinuousSample {
                kind: ProfilerKind::Eprof,
                timestamp_ns: 2_000_000,
                mfa: Some(sample_mfa("compute")),
                duration_ns: 80_000,
                calls: 4,
                msacc_state: None,
                profiler_cost_ns: 1_000,
            }
        ),
        AdmissionDecision::Admitted
    );
    assert_eq!(
        profiler.record_sample(
            3_000_000,
            600,
            ContinuousSample {
                kind: ProfilerKind::Fprof,
                timestamp_ns: 3_000_000,
                mfa: Some(sample_mfa("trace_fn")),
                duration_ns: 90_000,
                calls: 1,
                msacc_state: None,
                profiler_cost_ns: 1_000,
            }
        ),
        AdmissionDecision::Admitted
    );

    let msacc = profiler.build_msacc_data();
    assert_eq!(msacc.threads().len(), 1);
    assert_eq!(
        msacc.threads()[0].counters,
        vec![(MsaccState::Emulator, MsaccCounter::Microseconds(120))]
    );

    let cprof = profiler.build_cprof_analysis();
    assert_eq!(cprof.total_call_count(), 7);
    assert_eq!(cprof.modules()[0].module.as_str(), "demo_mod");

    let eprof = profiler.build_eprof_analysis();
    assert_eq!(eprof.totals(), (4, 80));

    let fprof = profiler.build_fprof_analysis();
    let timing = fprof.mfa(&sample_mfa("trace_fn")).expect("fprof mfa");
    assert_eq!(timing.cnt, 1);
    assert_eq!(timing.own, 90);
    assert_eq!(timing.acc, 90);

    let report = profiler.observer_effect_report(100_000_000);
    assert!(report.within_budget(100));
}
