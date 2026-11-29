//! A stand-in for an outside settlement audit service.
//!
//! Payment systems report each transfer to an outside party such as an
//! auditor or a partner bank. Those services usually accept an idempotency
//! key: a caller-chosen name for the request, so a retried report returns
//! the first receipt instead of being recorded twice. This module keeps the
//! reports in memory and counts how many times the ledger really called it.

use std::collections::BTreeMap;
use std::sync::Mutex;

struct Report {
    receipt: String,
    calls: u32,
}

static REPORTS: Mutex<BTreeMap<String, Report>> = Mutex::new(BTreeMap::new());

/// Report a transfer and return its receipt. A repeated `idempotency_key`
/// returns the receipt from the first report.
pub fn report_transfer(idempotency_key: &str, cents: i64) -> String {
    let mut reports = REPORTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let report = reports
        .entry(idempotency_key.to_owned())
        .or_insert_with(|| Report {
            receipt: format!("RCPT-{idempotency_key}-{cents}"),
            calls: 0,
        });
    report.calls += 1;
    report.receipt.clone()
}

/// How many times the gateway was called with `idempotency_key`.
pub fn calls_for(idempotency_key: &str) -> u32 {
    let reports = REPORTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    reports
        .get(idempotency_key)
        .map_or(0, |report| report.calls)
}
