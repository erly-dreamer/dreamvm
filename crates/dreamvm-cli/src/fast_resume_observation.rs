//! Maintainer-only fast-resume output for the non-distributed daemon.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use dreamvm_sched::fast_resume_observation::{FastResumeDeclineReason, FastResumeSnapshot};
use serde::Serialize;

/// Explicit output path understood by an observer-enabled daemon.
pub(crate) const OUTPUT_PATH_ENV: &str = "DREAMVM_PERF_FAST_RESUME_JSON";

#[derive(Debug, Serialize)]
struct FastResumeReport {
    schema: &'static str,
    scheduler_count: usize,
    attempts: u64,
    accepts: u64,
    declines: u64,
    decline_reasons: BTreeMap<&'static str, u64>,
}

fn reason_name(reason: FastResumeDeclineReason) -> &'static str {
    match reason {
        FastResumeDeclineReason::RunnableProcess => "runnable_process",
        FastResumeDeclineReason::ContinuationBurstLimit => "continuation_burst_limit",
        FastResumeDeclineReason::HaltDrain => "halt_drain",
        FastResumeDeclineReason::PendingHalt => "pending_halt",
        FastResumeDeclineReason::VmHalt => "vm_halt",
        FastResumeDeclineReason::NativeFinalizer => "native_finalizer",
        FastResumeDeclineReason::DueTimer => "due_timer",
        FastResumeDeclineReason::StagedWakeup => "staged_wakeup",
        FastResumeDeclineReason::PendingTrap => "pending_trap",
        FastResumeDeclineReason::PendingSignalArm => "pending_signal_arm",
        FastResumeDeclineReason::RegisteredSocket => "registered_socket",
        FastResumeDeclineReason::NativeMessageDelivery => "native_message_delivery",
        FastResumeDeclineReason::PendingPortMessage => "pending_port_message",
        FastResumeDeclineReason::IpTracer => "ip_tracer",
        FastResumeDeclineReason::OpenPort => "open_port",
        FastResumeDeclineReason::RustHost => "rust_host",
        FastResumeDeclineReason::ApplyResultRoute => "apply_result_route",
        FastResumeDeclineReason::DistributionInbox => "distribution_inbox",
        FastResumeDeclineReason::SchedulerInbox => "scheduler_inbox",
        FastResumeDeclineReason::AutoloadCompletion => "autoload_completion",
        FastResumeDeclineReason::CodeOperationInbox => "code_operation_inbox",
        FastResumeDeclineReason::OsSignal => "os_signal",
        FastResumeDeclineReason::ModuleTrace => "module_trace",
        FastResumeDeclineReason::CodeOperation => "code_operation",
        FastResumeDeclineReason::MicrostateAccounting => "microstate_accounting",
        FastResumeDeclineReason::SchedulerWallTime => "scheduler_wall_time",
        FastResumeDeclineReason::SystemProfile => "system_profile",
        FastResumeDeclineReason::SystemMonitor => "system_monitor",
    }
}

fn assert_accounting(attempts: u64, accepts: u64, declines: u64) {
    let accounted = accepts
        .checked_add(declines)
        .expect("fast-resume acceptance and decline totals overflow u64");
    assert_eq!(
        attempts, accounted,
        "fast-resume attempts must equal accepts plus declines"
    );
}

fn report_from_snapshots(
    scheduler_count: usize,
    snapshots: &[FastResumeSnapshot],
) -> FastResumeReport {
    assert_eq!(
        snapshots.len(),
        scheduler_count,
        "fast-resume output requires one stopped snapshot per scheduler"
    );

    let mut aggregate = FastResumeSnapshot::default();
    for snapshot in snapshots {
        aggregate.merge_from(*snapshot);
    }

    let attempts = aggregate.attempts();
    let accepts = aggregate.accepts();
    let declines = aggregate.declined();
    assert_accounting(attempts, accepts, declines);

    let decline_reasons = FastResumeDeclineReason::ALL
        .into_iter()
        .map(|reason| (reason_name(reason), aggregate.declines(reason)))
        .collect();

    FastResumeReport {
        schema: "dreamvm-fast-resume-v1",
        scheduler_count,
        attempts,
        accepts,
        declines,
        decline_reasons,
    }
}

fn encode_report(report: &FastResumeReport) -> Vec<u8> {
    let mut bytes = serde_json::to_vec_pretty(report)
        .expect("fast-resume report contains only serializable scalar values");
    bytes.push(b'\n');
    bytes
}

fn write_report(path: &Path, report: &FastResumeReport) {
    std::fs::write(path, encode_report(report)).unwrap_or_else(|error| {
        panic!(
            "cannot write {OUTPUT_PATH_ENV} output {}: {error}",
            path.display()
        )
    });
}

/// Merge stopped scheduler snapshots and write the requested deterministic
/// report. An unset environment variable is a no-op.
pub(crate) fn write_if_requested(scheduler_count: usize, snapshots: &[FastResumeSnapshot]) {
    let Some(path) = std::env::var_os(OUTPUT_PATH_ENV).map(PathBuf::from) else {
        return;
    };
    assert!(
        path.is_absolute(),
        "{OUTPUT_PATH_ENV} must name an absolute output path"
    );

    let report = report_from_snapshots(scheduler_count, snapshots);
    write_report(&path, &report);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merged_report_contains_every_reason_in_a_deterministic_schema() {
        let snapshots = [FastResumeSnapshot::default(), FastResumeSnapshot::default()];
        let report = report_from_snapshots(2, &snapshots);
        let first = encode_report(&report);
        let second = encode_report(&report);
        assert_eq!(first, second);

        let value: serde_json::Value = serde_json::from_slice(&first).unwrap();
        assert_eq!(value["schema"], "dreamvm-fast-resume-v1");
        assert_eq!(value["scheduler_count"], 2);
        assert_eq!(value["attempts"], 0);
        assert_eq!(value["accepts"], 0);
        assert_eq!(value["declines"], 0);
        let reasons = value["decline_reasons"].as_object().unwrap();
        assert_eq!(reasons.len(), FastResumeDeclineReason::ALL.len());
        for reason in FastResumeDeclineReason::ALL {
            assert_eq!(reasons[reason_name(reason)], 0);
        }
    }

    #[test]
    #[should_panic(expected = "attempts must equal accepts plus declines")]
    fn inconsistent_accounting_fails_loud() {
        assert_accounting(2, 1, 0);
    }

    #[test]
    fn report_bytes_write_exactly_to_the_requested_path() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("fast-resume.json");
        let report = report_from_snapshots(1, &[FastResumeSnapshot::default()]);
        let expected = encode_report(&report);

        write_report(&path, &report);

        assert_eq!(std::fs::read(path).unwrap(), expected);
    }
}
